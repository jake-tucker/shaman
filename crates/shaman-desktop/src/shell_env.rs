//! Reads the user's shell environment before the desktop app starts a Server on macOS and Linux
//! (spec E13, ADR-0083, ticket #783).
//!
//! An app opened from Finder or a desktop launcher has no shell `PATH`, and a Server finds its
//! Providers there. When the app is itself about to launch or replace a Server on Unix and none
//! of its standard streams is a terminal, it runs the user's shell in their home directory with
//! stdin on `/dev/null` and a session of its own, prints `/usr/bin/env -0` between two fresh
//! random marks, and lays the answer over the app's own environment.
//!
//! Never compiled or run on Windows. Never runs when attaching to a Server already running. Runs
//! afresh at each start and is never cached or written to disk; logs hold the outcome, timing,
//! exit status and head of stderr, never an environment variable's value.

/// Whether shell environment reading is compiled in for this platform (macOS and Linux only).
pub const ENABLED: bool = cfg!(unix);

/// Why a shell environment read attempt fell short.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ShellEnvCause {
    /// The shell did not finish within its timeout and its process group was ended.
    TimedOut,
    /// The shell exited without printing a whole environment block holding a `PATH`.
    Exited(Option<i32>),
    /// The resolved shell is not one whose arguments are known (or no shell file was found).
    ShellNotSupported(Option<String>),
    /// Spawning the shell process itself failed.
    FailedToStart,
}

impl ShellEnvCause {
    /// Short plain phrase naming the cause inside the notice strip sentence.
    pub fn phrase(&self) -> String {
        match self {
            ShellEnvCause::TimedOut => "timed out".to_owned(),
            ShellEnvCause::Exited(Some(code)) if *code != 0 => format!("exited with code {code}"),
            ShellEnvCause::Exited(_) => "exited".to_owned(),
            ShellEnvCause::ShellNotSupported(Some(name)) => {
                format!("shell not supported: {name}")
            }
            ShellEnvCause::ShellNotSupported(None) => "shell not supported".to_owned(),
            ShellEnvCause::FailedToStart => "could not start shell".to_owned(),
        }
    }
}

/// Which grade of shortfall a shell environment read came to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShellEnvGrade {
    /// First grade: the interactive attempt failed, and the login shell alone answered.
    LoginFallback,
    /// Second grade: neither attempt answered (or the shell was not run), so the Server starts
    /// with the app's own environment.
    Failed,
}

/// What one shell environment read came to, for the window's notice strip.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ShellEnvOutcome {
    /// The shell answered cleanly (first attempt for interactive shells, or login-only for
    /// `sh`/`dash`/`ksh`). Raises no notice.
    Clean,
    /// Skipped because a standard stream is a terminal. Raises no notice.
    Skipped,
    /// The read fell short and raises one notice in the strip.
    FellShort {
        grade: ShellEnvGrade,
        cause: ShellEnvCause,
    },
}

impl ShellEnvOutcome {
    /// The notice strip sentence for this outcome, or `None` when the read was clean or skipped.
    pub fn notice_text(&self) -> Option<String> {
        let ShellEnvOutcome::FellShort { grade, cause } = self else {
            return None;
        };
        let why = cause.phrase();
        Some(match grade {
            ShellEnvGrade::LoginFallback => format!(
                "Your shell's profile didn't finish loading ({why}), so Shaman read your login \
                 environment alone. Providers set up in the profile may not be found. Fix the \
                 profile, then restart the server."
            ),
            ShellEnvGrade::Failed => format!(
                "Shaman couldn't read your shell's environment ({why}). Providers set up there \
                 may not be found. Fix the profile, then restart the server."
            ),
        })
    }
}

#[cfg(unix)]
mod unix {
    use std::ffi::{CStr, OsStr, OsString};
    use std::io::{IsTerminal, Read};
    use std::os::unix::ffi::{OsStrExt, OsStringExt};
    use std::os::unix::process::{CommandExt, ExitStatusExt};
    use std::path::{Path, PathBuf};
    use std::process::{Child, Command, ExitStatus, Stdio};
    use std::sync::{Arc, mpsc};
    use std::time::{Duration, Instant};

    use shaman_managed_client::{ServerEnvironmentFuture, ServerEnvironmentSource};

    use super::{ShellEnvCause, ShellEnvGrade, ShellEnvOutcome};

    /// Default timeout for a login + interactive shell attempt (`bash`, `zsh`, `fish`).
    pub const DEFAULT_INTERACTIVE_TIMEOUT: Duration = Duration::from_secs(20);

    /// Default timeout for a login-only shell attempt (fallback, or sole attempt for `sh`/`dash`/`ksh`).
    pub const DEFAULT_LOGIN_TIMEOUT: Duration = Duration::from_secs(5);

    /// Default grace period between `SIGTERM` and `SIGKILL` sent to the timed-out process group.
    pub const DEFAULT_KILL_GRACE: Duration = Duration::from_millis(500);

    /// Variable given to the child shell so a user's startup file can detect the environment read.
    pub const RESOLVING_VAR: &str = "SHAMAN_RESOLVING_ENVIRONMENT";

    /// Variable given to the child shell against Oh My Zsh's interactive update prompt.
    pub const DISABLE_AUTO_UPDATE_VAR: &str = "DISABLE_AUTO_UPDATE";

    /// Maximum bytes kept from stdout while reading (protects memory against runaway banners).
    const MAX_STDOUT_BYTES: usize = 8 * 1024 * 1024;

    /// Maximum bytes kept from the head of stderr for diagnostics logging.
    const MAX_STDERR_HEAD_BYTES: usize = 512;

    /// Variable names dropped from the shell's answer before laying it over the app's environment.
    const DROPPED_NAMES: [&[u8]; 6] = [
        b"SHLVL",
        b"PWD",
        b"OLDPWD",
        b"_",
        b"SHAMAN_RESOLVING_ENVIRONMENT",
        b"DISABLE_AUTO_UPDATE",
    ];

    /// How a shell is asked for its environment.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum ShellKind {
        /// `bash`, `zsh`, `fish`: `-l -i -c`, then `-l -c` on any failure.
        InteractiveThenLogin,
        /// `sh`, `dash`, `ksh`: `-l -c` alone.
        LoginOnly,
    }

    /// Which attempt mode is being executed.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum AttemptMode {
        InteractiveLogin,
        LoginOnly,
    }

    /// Whether an OS input is read live on every [`read`] call or injected by a test.
    #[derive(Clone, Debug)]
    enum Source<T> {
        Live,
        Injected(T),
    }

    /// Configuration for reading the user's shell environment, with every OS input and timeout
    /// injectable for tests.
    #[derive(Clone, Debug)]
    pub struct ShellEnvConfig {
        shell_env: Source<Option<PathBuf>>,
        passwd_shell: Source<Option<PathBuf>>,
        home_dir: Source<Option<PathBuf>>,
        is_terminal: Source<bool>,
        interactive_timeout: Duration,
        login_timeout: Duration,
        kill_grace: Duration,
        extra_env: Vec<(OsString, OsString)>,
    }

    impl ShellEnvConfig {
        /// Reads live OS inputs (`$SHELL`, passwd entry, home directory, standard stream TTY
        /// status) afresh on every [`read`] call, with the production timeouts (20s interactive,
        /// 5s login, 500ms kill grace). Nothing is read or cached when constructed.
        pub fn system() -> Self {
            Self {
                shell_env: Source::Live,
                passwd_shell: Source::Live,
                home_dir: Source::Live,
                is_terminal: Source::Live,
                interactive_timeout: DEFAULT_INTERACTIVE_TIMEOUT,
                login_timeout: DEFAULT_LOGIN_TIMEOUT,
                kill_grace: DEFAULT_KILL_GRACE,
                extra_env: Vec::new(),
            }
        }

        /// Injects the `$SHELL` path.
        pub fn with_shell_env(mut self, path: Option<PathBuf>) -> Self {
            self.shell_env = Source::Injected(path);
            self
        }

        /// Injects the passwd entry's shell path.
        pub fn with_passwd_shell(mut self, path: Option<PathBuf>) -> Self {
            self.passwd_shell = Source::Injected(path);
            self
        }

        /// Injects the home directory the shell runs in.
        pub fn with_home_dir(mut self, path: Option<PathBuf>) -> Self {
            self.home_dir = Source::Injected(path);
            self
        }

        /// Injects whether any standard stream is a terminal.
        pub fn with_is_terminal(mut self, is_terminal: bool) -> Self {
            self.is_terminal = Source::Injected(is_terminal);
            self
        }

        /// Whether any standard stream is a terminal (or injected as one), in which case no
        /// shell environment read is run.
        pub fn is_terminal(&self) -> bool {
            match self.is_terminal {
                Source::Live => any_std_stream_is_terminal(),
                Source::Injected(value) => value,
            }
        }

        /// Injects the timeout for the login + interactive attempt.
        pub fn with_interactive_timeout(mut self, timeout: Duration) -> Self {
            self.interactive_timeout = timeout;
            self
        }

        /// Injects the timeout for the login-only attempt.
        pub fn with_login_timeout(mut self, timeout: Duration) -> Self {
            self.login_timeout = timeout;
            self
        }

        /// Injects the grace period between `SIGTERM` and `SIGKILL` when ending a timed-out
        /// process group.
        pub fn with_kill_grace(mut self, grace: Duration) -> Self {
            self.kill_grace = grace;
            self
        }

        /// Adds an environment variable passed to the child shell (for isolated test fixtures).
        pub fn with_extra_env(
            mut self,
            key: impl Into<OsString>,
            value: impl Into<OsString>,
        ) -> Self {
            self.extra_env.push((key.into(), value.into()));
            self
        }
    }

    /// Result of one shell environment read: the overlay entries to apply on top of the app's own
    /// environment, and the outcome for the window's notice strip.
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct ShellEnvRead {
        pub overlay: Vec<(OsString, OsString)>,
        pub outcome: ShellEnvOutcome,
    }

    /// [`ServerEnvironmentSource`] wired into `shaman-managed-client` by the desktop app: reads
    /// the shell environment afresh on a blocking worker thread before each Server launch or
    /// replacement, reporting the outcome to the window.
    pub struct DesktopShellEnvironment {
        config: ShellEnvConfig,
        on_outcome: Arc<dyn Fn(ShellEnvOutcome) + Send + Sync>,
    }

    impl DesktopShellEnvironment {
        pub fn new(
            config: ShellEnvConfig,
            on_outcome: impl Fn(ShellEnvOutcome) + Send + Sync + 'static,
        ) -> Self {
            Self {
                config,
                on_outcome: Arc::new(on_outcome),
            }
        }
    }

    impl ServerEnvironmentSource for DesktopShellEnvironment {
        fn read(&self) -> ServerEnvironmentFuture {
            let config = self.config.clone();
            let on_outcome = Arc::clone(&self.on_outcome);
            Box::pin(async move {
                let result = tokio::task::spawn_blocking(move || read(&config))
                    .await
                    .unwrap_or_else(|_| ShellEnvRead {
                        overlay: Vec::new(),
                        outcome: ShellEnvOutcome::FellShort {
                            grade: ShellEnvGrade::Failed,
                            cause: ShellEnvCause::FailedToStart,
                        },
                    });
                on_outcome(result.outcome);
                result.overlay
            })
        }
    }

    /// Structured diagnostic record emitted for every shell environment read. Holds only the
    /// outcome, timing, exit status, variable count, and truncated head of stderr — never an
    /// environment variable's value or stdout.
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub(super) struct ReadLog {
        pub(super) outcome: &'static str,
        pub(super) shell: Option<String>,
        pub(super) mode: Option<&'static str>,
        pub(super) cause: Option<String>,
        pub(super) elapsed_ms: u64,
        pub(super) exit_code: Option<i32>,
        pub(super) exit_signal: Option<i32>,
        pub(super) variable_count: usize,
        pub(super) stderr_head: String,
    }

    impl ReadLog {
        fn new(outcome: &'static str, elapsed: Duration) -> Self {
            Self {
                outcome,
                shell: None,
                mode: None,
                cause: None,
                elapsed_ms: elapsed.as_millis() as u64,
                exit_code: None,
                exit_signal: None,
                variable_count: 0,
                stderr_head: String::new(),
            }
        }
    }

    fn emit_log(record: &ReadLog, observer: &mut dyn FnMut(&ReadLog)) {
        observer(record);
        match record.outcome {
            "clean" | "skipped_terminal" => {
                tracing::info!(
                    outcome = record.outcome,
                    shell = record.shell.as_deref(),
                    mode = record.mode,
                    elapsed_ms = record.elapsed_ms,
                    exit_code = record.exit_code,
                    exit_signal = record.exit_signal,
                    variable_count = record.variable_count,
                    stderr_head = %record.stderr_head,
                    "shell environment read finished"
                );
            }
            _ => {
                tracing::warn!(
                    outcome = record.outcome,
                    shell = record.shell.as_deref(),
                    mode = record.mode,
                    cause = record.cause.as_deref(),
                    elapsed_ms = record.elapsed_ms,
                    exit_code = record.exit_code,
                    exit_signal = record.exit_signal,
                    variable_count = record.variable_count,
                    stderr_head = %record.stderr_head,
                    "shell environment read fell short"
                );
            }
        }
    }

    /// Performs one fresh read of the shell's environment according to `config`.
    pub fn read(config: &ShellEnvConfig) -> ShellEnvRead {
        read_with_log_observer(config, &mut |_| {})
    }

    pub(super) fn read_with_log_observer(
        config: &ShellEnvConfig,
        observer: &mut dyn FnMut(&ReadLog),
    ) -> ShellEnvRead {
        let started = Instant::now();
        if config.is_terminal() {
            emit_log(
                &ReadLog::new("skipped_terminal", started.elapsed()),
                observer,
            );
            return ShellEnvRead {
                overlay: Vec::new(),
                outcome: ShellEnvOutcome::Skipped,
            };
        }

        let needs_passwd =
            matches!(config.passwd_shell, Source::Live) || matches!(config.home_dir, Source::Live);
        let passwd = needs_passwd.then(passwd_entry).flatten();

        let shell_env = match &config.shell_env {
            Source::Live => std::env::var_os("SHELL")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from),
            Source::Injected(value) => value.clone(),
        };
        let passwd_shell = match &config.passwd_shell {
            Source::Live => passwd.as_ref().and_then(|entry| entry.shell.clone()),
            Source::Injected(value) => value.clone(),
        };
        let home_dir = match &config.home_dir {
            Source::Live => std::env::var_os("HOME")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
                .or_else(|| passwd.as_ref().and_then(|entry| entry.home.clone())),
            Source::Injected(value) => value.clone(),
        };

        let Some(shell_path) = resolve_shell_path(shell_env.as_deref(), passwd_shell.as_deref())
        else {
            emit_log(
                &ReadLog {
                    cause: Some("no_shell".to_owned()),
                    ..ReadLog::new("failed", started.elapsed())
                },
                observer,
            );
            return ShellEnvRead {
                overlay: Vec::new(),
                outcome: ShellEnvOutcome::FellShort {
                    grade: ShellEnvGrade::Failed,
                    cause: ShellEnvCause::ShellNotSupported(None),
                },
            };
        };

        let shell_name = shell_path
            .file_name()
            .and_then(|name| name.to_str())
            .map(ToOwned::to_owned);
        let Some(kind) = classify_shell(shell_name.as_deref()) else {
            emit_log(
                &ReadLog {
                    shell: shell_name.clone(),
                    cause: Some("shell_not_supported".to_owned()),
                    ..ReadLog::new("failed", started.elapsed())
                },
                observer,
            );
            return ShellEnvRead {
                overlay: Vec::new(),
                outcome: ShellEnvOutcome::FellShort {
                    grade: ShellEnvGrade::Failed,
                    cause: ShellEnvCause::ShellNotSupported(shell_name),
                },
            };
        };

        match kind {
            ShellKind::InteractiveThenLogin => {
                let interactive = run_attempt(
                    &shell_path,
                    AttemptMode::InteractiveLogin,
                    config.interactive_timeout,
                    home_dir.as_deref(),
                    config,
                );
                match interactive.parsed {
                    Some(overlay) => {
                        emit_log(
                            &ReadLog {
                                shell: shell_name,
                                mode: Some("login_interactive"),
                                exit_code: interactive.exit_code,
                                exit_signal: interactive.exit_signal,
                                variable_count: overlay.len(),
                                stderr_head: interactive.stderr_head,
                                ..ReadLog::new("clean", started.elapsed())
                            },
                            observer,
                        );
                        ShellEnvRead {
                            overlay,
                            outcome: ShellEnvOutcome::Clean,
                        }
                    }
                    None => {
                        let interactive_cause = interactive.failure_cause();
                        emit_log(
                            &ReadLog {
                                shell: shell_name.clone(),
                                mode: Some("login_interactive"),
                                cause: Some(interactive_cause.phrase()),
                                exit_code: interactive.exit_code,
                                exit_signal: interactive.exit_signal,
                                stderr_head: interactive.stderr_head,
                                ..ReadLog::new("interactive_failed", interactive.elapsed)
                            },
                            observer,
                        );
                        let login = run_attempt(
                            &shell_path,
                            AttemptMode::LoginOnly,
                            config.login_timeout,
                            home_dir.as_deref(),
                            config,
                        );
                        match login.parsed {
                            Some(overlay) => {
                                emit_log(
                                    &ReadLog {
                                        shell: shell_name,
                                        mode: Some("login_only"),
                                        cause: Some(interactive_cause.phrase()),
                                        exit_code: login.exit_code,
                                        exit_signal: login.exit_signal,
                                        variable_count: overlay.len(),
                                        stderr_head: login.stderr_head,
                                        ..ReadLog::new("login_fallback", started.elapsed())
                                    },
                                    observer,
                                );
                                ShellEnvRead {
                                    overlay,
                                    outcome: ShellEnvOutcome::FellShort {
                                        grade: ShellEnvGrade::LoginFallback,
                                        cause: interactive_cause,
                                    },
                                }
                            }
                            None => {
                                let login_cause = login.failure_cause();
                                let reported_cause =
                                    choose_combined_cause(interactive_cause, login_cause);
                                emit_log(
                                    &ReadLog {
                                        shell: shell_name,
                                        mode: Some("login_only"),
                                        cause: Some(reported_cause.phrase()),
                                        exit_code: login.exit_code,
                                        exit_signal: login.exit_signal,
                                        stderr_head: login.stderr_head,
                                        ..ReadLog::new("failed", started.elapsed())
                                    },
                                    observer,
                                );
                                ShellEnvRead {
                                    overlay: Vec::new(),
                                    outcome: ShellEnvOutcome::FellShort {
                                        grade: ShellEnvGrade::Failed,
                                        cause: reported_cause,
                                    },
                                }
                            }
                        }
                    }
                }
            }
            ShellKind::LoginOnly => {
                let login = run_attempt(
                    &shell_path,
                    AttemptMode::LoginOnly,
                    config.login_timeout,
                    home_dir.as_deref(),
                    config,
                );
                match login.parsed {
                    Some(overlay) => {
                        emit_log(
                            &ReadLog {
                                shell: shell_name,
                                mode: Some("login_only"),
                                exit_code: login.exit_code,
                                exit_signal: login.exit_signal,
                                variable_count: overlay.len(),
                                stderr_head: login.stderr_head,
                                ..ReadLog::new("clean", started.elapsed())
                            },
                            observer,
                        );
                        ShellEnvRead {
                            overlay,
                            outcome: ShellEnvOutcome::Clean,
                        }
                    }
                    None => {
                        let cause = login.failure_cause();
                        emit_log(
                            &ReadLog {
                                shell: shell_name,
                                mode: Some("login_only"),
                                cause: Some(cause.phrase()),
                                exit_code: login.exit_code,
                                exit_signal: login.exit_signal,
                                stderr_head: login.stderr_head,
                                ..ReadLog::new("failed", started.elapsed())
                            },
                            observer,
                        );
                        ShellEnvRead {
                            overlay: Vec::new(),
                            outcome: ShellEnvOutcome::FellShort {
                                grade: ShellEnvGrade::Failed,
                                cause,
                            },
                        }
                    }
                }
            }
        }
    }

    fn choose_combined_cause(interactive: ShellEnvCause, login: ShellEnvCause) -> ShellEnvCause {
        match (&interactive, &login) {
            (ShellEnvCause::TimedOut, ShellEnvCause::Exited(None | Some(0))) => interactive,
            _ => login,
        }
    }

    fn any_std_stream_is_terminal() -> bool {
        std::io::stdin().is_terminal()
            || std::io::stdout().is_terminal()
            || std::io::stderr().is_terminal()
    }

    fn resolve_shell_path(
        shell_env: Option<&Path>,
        passwd_shell: Option<&Path>,
    ) -> Option<PathBuf> {
        if let Some(shell) = shell_env
            && shell.is_file()
        {
            return Some(shell.to_owned());
        }
        if let Some(shell) = passwd_shell
            && shell.is_file()
        {
            return Some(shell.to_owned());
        }
        None
    }

    fn classify_shell(name: Option<&str>) -> Option<ShellKind> {
        match name? {
            "bash" | "zsh" | "fish" => Some(ShellKind::InteractiveThenLogin),
            "sh" | "dash" | "ksh" => Some(ShellKind::LoginOnly),
            _ => None,
        }
    }

    pub(super) struct PasswdEntry {
        shell: Option<PathBuf>,
        home: Option<PathBuf>,
    }

    pub(super) fn passwd_entry() -> Option<PasswdEntry> {
        // SAFETY: geteuid has no preconditions and never fails.
        let uid = unsafe { libc::geteuid() };
        let mut buf_len = {
            // SAFETY: sysconf(_SC_GETPW_R_SIZE_MAX) is safe to call.
            let suggested = unsafe { libc::sysconf(libc::_SC_GETPW_R_SIZE_MAX) };
            usize::try_from(suggested)
                .ok()
                .filter(|&n| n > 0)
                .unwrap_or(1024)
        };
        loop {
            let mut pwd = std::mem::MaybeUninit::<libc::passwd>::zeroed();
            let mut buf = vec![0u8; buf_len];
            let mut result: *mut libc::passwd = std::ptr::null_mut();
            // SAFETY: pwd, buf and result are valid writable pointers of the stated sizes.
            let rc = unsafe {
                libc::getpwuid_r(
                    uid,
                    pwd.as_mut_ptr(),
                    buf.as_mut_ptr().cast::<libc::c_char>(),
                    buf.len(),
                    &mut result,
                )
            };
            if rc == libc::ERANGE && buf_len < 1024 * 1024 {
                buf_len *= 2;
                continue;
            }
            if rc != 0 || result.is_null() {
                return None;
            }
            // SAFETY: getpwuid_r succeeded and returned non-null, pointing into pwd whose strings
            // live in buf for the remainder of this iteration.
            let pwd = unsafe { pwd.assume_init() };
            let read_path = |ptr: *const libc::c_char| -> Option<PathBuf> {
                if ptr.is_null() {
                    return None;
                }
                let bytes = unsafe { CStr::from_ptr(ptr) }.to_bytes();
                (!bytes.is_empty()).then(|| PathBuf::from(OsStr::from_bytes(bytes)))
            };
            return Some(PasswdEntry {
                shell: read_path(pwd.pw_shell),
                home: read_path(pwd.pw_dir),
            });
        }
    }

    struct AttemptResult {
        parsed: Option<Vec<(OsString, OsString)>>,
        timed_out: bool,
        spawn_failed: bool,
        exit_code: Option<i32>,
        exit_signal: Option<i32>,
        stderr_head: String,
        elapsed: Duration,
    }

    impl AttemptResult {
        fn failure_cause(&self) -> ShellEnvCause {
            if self.spawn_failed {
                ShellEnvCause::FailedToStart
            } else if self.timed_out {
                ShellEnvCause::TimedOut
            } else {
                ShellEnvCause::Exited(self.exit_code)
            }
        }
    }

    fn fresh_mark() -> String {
        format!("__SHAMAN_ENV_{}__", uuid::Uuid::new_v4().simple())
    }

    fn run_attempt(
        shell: &Path,
        mode: AttemptMode,
        timeout: Duration,
        home_dir: Option<&Path>,
        config: &ShellEnvConfig,
    ) -> AttemptResult {
        let started = Instant::now();
        let mark = fresh_mark();
        let script = format!("printf {mark}; /usr/bin/env -0; printf {mark}");

        let mut command = Command::new(shell);
        match mode {
            AttemptMode::InteractiveLogin => {
                command.args(["-l", "-i", "-c", &script]);
            }
            AttemptMode::LoginOnly => {
                command.args(["-l", "-c", &script]);
            }
        }
        if let Some(home) = home_dir
            && home.is_dir()
        {
            command.current_dir(home);
        }
        for (key, value) in &config.extra_env {
            command.env(key, value);
        }
        command
            .env(RESOLVING_VAR, "1")
            .env(DISABLE_AUTO_UPDATE_VAR, "true")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        // SAFETY: setsid() is async-signal-safe (POSIX.1-2001). Creating a new session puts the
        // shell and its descendants into a fresh process group whose pgid equals the child's pid,
        // and detaches from any controlling terminal so interactive startup files cannot prompt
        // on /dev/tty.
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }

        let mut child = match command.spawn() {
            Ok(child) => child,
            Err(_) => {
                return AttemptResult {
                    parsed: None,
                    timed_out: false,
                    spawn_failed: true,
                    exit_code: None,
                    exit_signal: None,
                    stderr_head: String::new(),
                    elapsed: started.elapsed(),
                };
            }
        };

        let pid = child.id() as libc::pid_t;
        let stdout_pipe = child.stdout.take();
        let stderr_pipe = child.stderr.take();

        let (stdout_tx, stdout_rx) = mpsc::channel();
        let stdout_handle = std::thread::Builder::new()
            .name("shaman-shell-env-stdout".to_owned())
            .spawn(move || {
                let bytes = stdout_pipe
                    .map(|pipe| read_bounded_and_drain(pipe, MAX_STDOUT_BYTES))
                    .unwrap_or_default();
                let _ = stdout_tx.send(bytes);
            })
            .ok();

        let (stderr_tx, stderr_rx) = mpsc::channel();
        let stderr_handle = std::thread::Builder::new()
            .name("shaman-shell-env-stderr".to_owned())
            .spawn(move || {
                let bytes = stderr_pipe
                    .map(|pipe| read_bounded_and_drain(pipe, MAX_STDERR_HEAD_BYTES))
                    .unwrap_or_default();
                let _ = stderr_tx.send(bytes);
            })
            .ok();

        let deadline = started + timeout;
        let mut status: Option<ExitStatus> = None;
        let mut timed_out = false;

        loop {
            match child.try_wait() {
                Ok(Some(exited)) => {
                    status = Some(exited);
                    break;
                }
                Ok(None) => {}
                Err(_) => break,
            }
            let now = Instant::now();
            if now >= deadline {
                timed_out = true;
                status = kill_process_group(pid, &mut child, config.kill_grace);
                break;
            }
            std::thread::sleep((deadline - now).min(Duration::from_millis(5)));
        }

        // Wait for stdout to reach EOF within the remaining deadline. If a background grandchild
        // kept stdout open after the shell exited, end the process group at the deadline so we
        // never hang. If a detached (`setsid`) descendant outside the process group still holds
        // stdout open after the timeout, abandon the reader thread rather than blocking in join().
        let (stdout_bytes, stdout_closed) = if timed_out {
            // Timed out already: stdout is discarded, so only join if the reader finished promptly.
            match stdout_rx.recv_timeout(Duration::from_millis(50)) {
                Ok(bytes) => (bytes, true),
                Err(_) => (Vec::new(), false),
            }
        } else {
            let remaining = deadline.saturating_duration_since(Instant::now());
            match stdout_rx.recv_timeout(remaining) {
                Ok(bytes) => (bytes, true),
                Err(_) => {
                    timed_out = true;
                    let _ = kill_process_group(pid, &mut child, config.kill_grace);
                    match stdout_rx.recv_timeout(Duration::from_millis(50)) {
                        Ok(bytes) => (bytes, true),
                        Err(_) => (Vec::new(), false),
                    }
                }
            }
        };

        // Collect the head of stderr if its pipe closed cleanly; never block long or join if a
        // detached descendant kept stderr open.
        let stderr_wait = if timed_out {
            Duration::from_millis(100)
        } else {
            deadline
                .saturating_duration_since(Instant::now())
                .min(Duration::from_millis(100))
        };
        let (stderr_bytes, stderr_closed) = match stderr_rx.recv_timeout(stderr_wait) {
            Ok(bytes) => (bytes, true),
            Err(_) => (Vec::new(), false),
        };
        let stderr_head = String::from_utf8_lossy(&stderr_bytes).trim().to_owned();

        if stdout_closed && let Some(handle) = stdout_handle {
            let _ = handle.join();
        }
        if stderr_closed && let Some(handle) = stderr_handle {
            let _ = handle.join();
        }

        let parsed = if timed_out {
            None
        } else {
            extract_block(&stdout_bytes, mark.as_bytes()).and_then(parse_env_block)
        };

        AttemptResult {
            parsed,
            timed_out,
            spawn_failed: false,
            exit_code: status.and_then(|s| s.code()),
            exit_signal: status.and_then(|s| s.signal()),
            stderr_head,
            elapsed: started.elapsed(),
        }
    }

    /// Reads up to `limit` bytes from `reader`, then drains any remaining bytes so the child never
    /// blocks writing to a full pipe buffer.
    fn read_bounded_and_drain(mut reader: impl Read, limit: usize) -> Vec<u8> {
        let mut kept = Vec::new();
        let mut chunk = [0u8; 4096];
        loop {
            match reader.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => {
                    if kept.len() < limit {
                        let take = (limit - kept.len()).min(n);
                        kept.extend_from_slice(&chunk[..take]);
                    }
                }
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
        kept
    }

    /// Sends `SIGTERM` to the entire process group `-pid`, waits up to `grace` for both the child
    /// and every member of its process group to exit, then escalates to `SIGKILL` if any remain.
    fn kill_process_group(
        pid: libc::pid_t,
        child: &mut Child,
        grace: Duration,
    ) -> Option<ExitStatus> {
        if pid <= 0 {
            let _ = child.kill();
            return child.wait().ok();
        }
        // SAFETY: sending SIGTERM to process group `-pid`, which we created via setsid().
        unsafe {
            libc::kill(-pid, libc::SIGTERM);
        }

        let grace_deadline = Instant::now() + grace;
        let mut status = child.try_wait().ok().flatten();
        while Instant::now() < grace_deadline {
            if status.is_none() {
                status = child.try_wait().ok().flatten();
            }
            if status.is_some() && !process_group_alive(pid) {
                return status;
            }
            let remaining = grace_deadline.saturating_duration_since(Instant::now());
            std::thread::sleep(remaining.min(Duration::from_millis(5)));
        }

        // Still alive (child or grandchild): escalate the whole process group to SIGKILL.
        // SAFETY: sending SIGKILL to process group `-pid`, which we created via setsid().
        unsafe {
            libc::kill(-pid, libc::SIGKILL);
        }
        if status.is_none() {
            status = child.wait().ok();
        }
        // Give the kernel a brief window to finish tearing down killed grandchildren so callers
        // observing process liveness immediately after return see the group gone.
        let settle = Instant::now() + Duration::from_millis(100);
        while process_group_alive(pid) && Instant::now() < settle {
            std::thread::sleep(Duration::from_millis(2));
        }
        status
    }

    fn process_group_alive(pgid: libc::pid_t) -> bool {
        // SAFETY: signal 0 tests whether any process remains in process group `-pgid`.
        let rc = unsafe { libc::kill(-pgid, 0) };
        if rc == 0 {
            return true;
        }
        std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
    }

    fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
        if needle.is_empty() || needle.len() > haystack.len() {
            return None;
        }
        haystack.windows(needle.len()).position(|w| w == needle)
    }

    fn rfind_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
        if needle.is_empty() || needle.len() > haystack.len() {
            return None;
        }
        haystack.windows(needle.len()).rposition(|w| w == needle)
    }

    /// Extracts the bytes between the first and last occurrences of `mark` on stdout.
    pub(super) fn extract_block<'a>(stdout: &'a [u8], mark: &[u8]) -> Option<&'a [u8]> {
        let first = find_subslice(stdout, mark)?;
        let after_first = first + mark.len();
        let last = rfind_subslice(stdout, mark)?;
        (last >= after_first).then(|| &stdout[after_first..last])
    }

    /// Splits a NUL-separated `env -0` block into `(key, value)` pairs, requiring a non-empty
    /// `PATH` and dropping `SHLVL`, `PWD`, `OLDPWD`, `_` and the two Shaman control variables.
    pub(super) fn parse_env_block(block: &[u8]) -> Option<Vec<(OsString, OsString)>> {
        let mut has_path = false;
        let mut entries = Vec::new();
        for record in block.split(|&byte| byte == 0) {
            if record.is_empty() {
                continue;
            }
            let Some(eq) = record.iter().position(|&byte| byte == b'=') else {
                continue;
            };
            let key = &record[..eq];
            let value = &record[eq + 1..];
            if key.is_empty() {
                continue;
            }
            if key == b"PATH" && !value.is_empty() {
                has_path = true;
            }
            if DROPPED_NAMES.contains(&key) {
                continue;
            }
            entries.push((
                OsString::from_vec(key.to_vec()),
                OsString::from_vec(value.to_vec()),
            ));
        }
        has_path.then_some(entries)
    }
}

#[cfg(unix)]
pub use unix::{
    DEFAULT_INTERACTIVE_TIMEOUT, DEFAULT_KILL_GRACE, DEFAULT_LOGIN_TIMEOUT,
    DISABLE_AUTO_UPDATE_VAR, DesktopShellEnvironment, RESOLVING_VAR, ShellEnvConfig, ShellEnvRead,
    read,
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clean_and_skipped_outcomes_raise_no_notice() {
        assert_eq!(ShellEnvOutcome::Clean.notice_text(), None);
        assert_eq!(ShellEnvOutcome::Skipped.notice_text(), None);
    }

    #[test]
    fn notice_wording_matches_both_spec_grades_and_names_each_cause_without_capitalising_domain_terms()
     {
        let first_timed_out = ShellEnvOutcome::FellShort {
            grade: ShellEnvGrade::LoginFallback,
            cause: ShellEnvCause::TimedOut,
        }
        .notice_text()
        .unwrap();
        assert_eq!(
            first_timed_out,
            "Your shell's profile didn't finish loading (timed out), so Shaman read your login \
             environment alone. Providers set up in the profile may not be found. Fix the \
             profile, then restart the server."
        );

        let first_exited = ShellEnvOutcome::FellShort {
            grade: ShellEnvGrade::LoginFallback,
            cause: ShellEnvCause::Exited(Some(2)),
        }
        .notice_text()
        .unwrap();
        assert_eq!(
            first_exited,
            "Your shell's profile didn't finish loading (exited with code 2), so Shaman read your \
             login environment alone. Providers set up in the profile may not be found. Fix the \
             profile, then restart the server."
        );

        let second_timed_out = ShellEnvOutcome::FellShort {
            grade: ShellEnvGrade::Failed,
            cause: ShellEnvCause::TimedOut,
        }
        .notice_text()
        .unwrap();
        assert_eq!(
            second_timed_out,
            "Shaman couldn't read your shell's environment (timed out). Providers set up there \
             may not be found. Fix the profile, then restart the server."
        );

        let second_exited = ShellEnvOutcome::FellShort {
            grade: ShellEnvGrade::Failed,
            cause: ShellEnvCause::Exited(None),
        }
        .notice_text()
        .unwrap();
        assert_eq!(
            second_exited,
            "Shaman couldn't read your shell's environment (exited). Providers set up there may \
             not be found. Fix the profile, then restart the server."
        );

        let second_unsupported = ShellEnvOutcome::FellShort {
            grade: ShellEnvGrade::Failed,
            cause: ShellEnvCause::ShellNotSupported(Some("nushell".to_owned())),
        }
        .notice_text()
        .unwrap();
        assert_eq!(
            second_unsupported,
            "Shaman couldn't read your shell's environment (shell not supported: nushell). \
             Providers set up there may not be found. Fix the profile, then restart the server."
        );

        for said in [
            first_timed_out,
            first_exited,
            second_timed_out,
            second_exited,
            second_unsupported,
        ] {
            for term in ["Server", "Channel", "Client"] {
                assert!(!said.contains(term), "capitalised domain term in {said:?}");
            }
        }
    }

    // Case 16 (ticket #783): Windows — compiled out.
    #[cfg(windows)]
    #[test]
    fn windows_compiles_out_shell_environment_reading() {
        const { assert!(!ENABLED) };
    }

    #[cfg(unix)]
    mod unix_tests {
        use std::collections::HashMap;
        use std::ffi::OsString;
        use std::os::unix::ffi::OsStringExt;
        use std::os::unix::fs::PermissionsExt;
        use std::path::{Path, PathBuf};
        use std::time::{Duration, Instant};

        use super::*;

        /// Writes an executable POSIX shell script named `name` inside `dir`.
        fn write_script(dir: &Path, name: &str, body: &str) -> PathBuf {
            let path = dir.join(name);
            let script = format!("#!/bin/sh\n{body}\n");
            std::fs::write(&path, script).unwrap();
            let mut perms = std::fs::metadata(&path).unwrap().permissions();
            perms.set_mode(0o755);
            std::fs::set_permissions(&path, perms).unwrap();
            path
        }

        fn base_config(dir: &Path, shell: PathBuf) -> ShellEnvConfig {
            ShellEnvConfig::system()
                .with_shell_env(Some(shell))
                .with_passwd_shell(None)
                .with_home_dir(Some(dir.to_owned()))
                .with_is_terminal(false)
                // Long past what any answers in, a loaded machine's included:
                // a test of a shell that never does sets its own.
                .with_interactive_timeout(Duration::from_secs(30))
                .with_login_timeout(Duration::from_secs(30))
                .with_kill_grace(Duration::from_millis(80))
        }

        fn overlay_map(read: &ShellEnvRead) -> HashMap<OsString, OsString> {
            read.overlay.iter().cloned().collect()
        }

        /// Extracts the mark from `$cmd` (the `-c` argument) inside a stand-in shell script.
        const EXTRACT_MARK: &str = r#"
cmd=""
while [ $# -gt 0 ]; do
    if [ "$1" = "-c" ]; then
        shift
        cmd="$1"
        break
    fi
    shift
done
mark=$(printf '%s' "$cmd" | sed 's/^printf \([^;]*\);.*/\1/')
"#;

        // Case 1: Clean answer -> laid over, no notice.
        // Also verifies stdin is /dev/null, child has its own session, both control variables are
        // set, cwd is home_dir, fresh random marks are used, and nothing is written to disk.
        /// What reading `config` comes to, and how long it took, its
        /// interactive attempt timed out once what it starts has written
        /// `pid_file`, as a test of what the timeout kills must have it. How
        /// long that takes is the machine's: a timeout of `given` falling
        /// before it killed nothing yet, so the next is twice as long.
        fn read_timing_out_past(
            pid_file: &Path,
            mut given: Duration,
            config: &ShellEnvConfig,
        ) -> (ShellEnvRead, Duration) {
            loop {
                let started = Instant::now();
                let result = read(&config.clone().with_interactive_timeout(given));
                let begun = std::fs::read_to_string(pid_file)
                    .is_ok_and(|written| written.trim().parse::<libc::pid_t>().is_ok());
                if begun || given > Duration::from_secs(10) {
                    return (result, started.elapsed());
                }
                given *= 2;
            }
        }

        #[test]
        fn case_01_clean_answer_sets_session_stdin_cwd_and_control_vars() {
            let dir = tempfile::tempdir().unwrap();
            let home = dir.path().join("home");
            std::fs::create_dir(&home).unwrap();
            let shell = write_script(
                dir.path(),
                "zsh",
                &format!(
                    r#"{EXTRACT_MARK}
stdin_is_tty=no
if [ -t 0 ]; then stdin_is_tty=yes; fi
stdin_eof=no
if ! read -r _line; then stdin_eof=yes; fi
my_pid=$$
my_pgid=$(ps -o pgid= -p $$ | tr -d ' ')
printf '%s' "$mark"
printf 'PATH=/custom/providers/bin:/usr/bin\0'
printf 'TEST_STDIN_TTY=%s\0' "$stdin_is_tty"
printf 'TEST_STDIN_EOF=%s\0' "$stdin_eof"
printf 'TEST_OWN_PGID=%s\0' "$([ "$my_pid" = "$my_pgid" ] && echo yes || echo no)"
printf 'TEST_CWD=%s\0' "$(pwd)"
printf 'TEST_RESOLVING=%s\0' "$SHAMAN_RESOLVING_ENVIRONMENT"
printf 'TEST_DISABLE_UPDATE=%s\0' "$DISABLE_AUTO_UPDATE"
printf 'TEST_SEEN_MARK=%s\0' "$mark"
printf '%s' "$mark"
"#
                ),
            );
            let config = base_config(&home, shell);
            let first = read(&config);
            assert_eq!(first.outcome, ShellEnvOutcome::Clean);
            let map = overlay_map(&first);
            assert_eq!(
                map.get(&OsString::from("PATH")),
                Some(&OsString::from("/custom/providers/bin:/usr/bin"))
            );
            assert_eq!(
                map.get(&OsString::from("TEST_STDIN_TTY")),
                Some(&OsString::from("no"))
            );
            assert_eq!(
                map.get(&OsString::from("TEST_STDIN_EOF")),
                Some(&OsString::from("yes"))
            );
            assert_eq!(
                map.get(&OsString::from("TEST_OWN_PGID")),
                Some(&OsString::from("yes"))
            );
            assert_eq!(
                map.get(&OsString::from("TEST_CWD")),
                Some(&std::fs::canonicalize(&home).unwrap().into_os_string())
            );
            assert_eq!(
                map.get(&OsString::from("TEST_RESOLVING")),
                Some(&OsString::from("1"))
            );
            assert_eq!(
                map.get(&OsString::from("TEST_DISABLE_UPDATE")),
                Some(&OsString::from("true"))
            );

            // A second read generates a fresh random mark.
            let second = read(&config);
            assert_eq!(second.outcome, ShellEnvOutcome::Clean);
            let map2 = overlay_map(&second);
            assert_ne!(
                map.get(&OsString::from("TEST_SEEN_MARK")),
                map2.get(&OsString::from("TEST_SEEN_MARK")),
                "each read uses a fresh random mark"
            );

            // Nothing was written to disk in home.
            assert_eq!(
                std::fs::read_dir(&home).unwrap().count(),
                0,
                "shell env reader writes nothing to disk"
            );
        }

        // Case 2: Banner before and after the block -> as clean.
        #[test]
        fn case_02_banner_before_and_after_the_block_is_clean() {
            let dir = tempfile::tempdir().unwrap();
            let shell = write_script(
                dir.path(),
                "zsh",
                &format!(
                    r#"{EXTRACT_MARK}
printf 'Welcome to zsh!\nMOTD line 2\n'
printf '%s' "$mark"
printf 'PATH=/banner/bin\0BANNER_OK=yes\0'
printf '%s' "$mark"
printf '\nGoodbye banner!\n'
"#
                ),
            );
            let result = read(&base_config(dir.path(), shell));
            assert_eq!(result.outcome, ShellEnvOutcome::Clean);
            let map = overlay_map(&result);
            assert_eq!(
                map.get(&OsString::from("PATH")),
                Some(&OsString::from("/banner/bin"))
            );
            assert_eq!(
                map.get(&OsString::from("BANNER_OK")),
                Some(&OsString::from("yes"))
            );
        }

        // Case 3: A variable holding the mark -> as clean.
        #[test]
        fn case_03_a_variable_holding_the_mark_is_clean() {
            let dir = tempfile::tempdir().unwrap();
            let shell = write_script(
                dir.path(),
                "bash",
                &format!(
                    r#"{EXTRACT_MARK}
printf '%s' "$mark"
printf 'BEFORE=1\0HOLDING_MARK=prefix-%s-suffix\0PATH=/mark/bin\0AFTER=2\0' "$mark"
printf '%s' "$mark"
"#
                ),
            );
            let result = read(&base_config(dir.path(), shell));
            assert_eq!(result.outcome, ShellEnvOutcome::Clean);
            let map = overlay_map(&result);
            assert_eq!(
                map.get(&OsString::from("BEFORE")),
                Some(&OsString::from("1"))
            );
            assert_eq!(
                map.get(&OsString::from("AFTER")),
                Some(&OsString::from("2"))
            );
            assert_eq!(
                map.get(&OsString::from("PATH")),
                Some(&OsString::from("/mark/bin"))
            );
            let held = map
                .get(&OsString::from("HOLDING_MARK"))
                .unwrap()
                .to_string_lossy();
            assert!(
                held.starts_with("prefix-__SHAMAN_ENV_") && held.ends_with("__-suffix"),
                "unexpected HOLDING_MARK: {held}"
            );
        }

        // Case 4: A value with a newline, or not UTF-8 -> carried whole.
        #[test]
        fn case_04_value_with_newline_or_non_utf8_is_carried_whole() {
            let dir = tempfile::tempdir().unwrap();
            let shell = write_script(
                dir.path(),
                "bash",
                &format!(
                    r#"{EXTRACT_MARK}
printf '%s' "$mark"
printf 'PATH=/utf/bin\0MULTILINE=line1\nline2\nline3=with=equals\0NON_UTF8=\377\376raw\0'
printf '%s' "$mark"
"#
                ),
            );
            let result = read(&base_config(dir.path(), shell));
            assert_eq!(result.outcome, ShellEnvOutcome::Clean);
            let map = overlay_map(&result);
            assert_eq!(
                map.get(&OsString::from("MULTILINE")),
                Some(&OsString::from("line1\nline2\nline3=with=equals"))
            );
            assert_eq!(
                map.get(&OsString::from("NON_UTF8")),
                Some(&OsString::from_vec(vec![0xff, 0xfe, b'r', b'a', b'w']))
            );
        }

        // Case 5: Nonzero exit after a whole block -> block taken, no notice.
        #[test]
        fn case_05_nonzero_exit_after_a_whole_block_takes_block_with_no_notice() {
            let dir = tempfile::tempdir().unwrap();
            let log_calls = dir.path().join("calls");
            let shell = write_script(
                dir.path(),
                "zsh",
                &format!(
                    r#"echo "$@" >> '{}'
{EXTRACT_MARK}
printf '%s' "$mark"
printf 'PATH=/nonzero/bin\0TAKEN=yes\0'
printf '%s' "$mark"
exit 42
"#,
                    log_calls.display()
                ),
            );
            let result = read(&base_config(dir.path(), shell));
            assert_eq!(result.outcome, ShellEnvOutcome::Clean);
            assert_eq!(result.outcome.notice_text(), None);
            let map = overlay_map(&result);
            assert_eq!(
                map.get(&OsString::from("TAKEN")),
                Some(&OsString::from("yes"))
            );
            // Must not have fallen back to a second attempt.
            let calls = std::fs::read_to_string(&log_calls).unwrap();
            assert_eq!(calls.lines().count(), 1, "expected one attempt: {calls}");
        }

        // Case 6: Nonzero exit, no block -> login shell alone asked; notice of the first grade.
        #[test]
        fn case_06_nonzero_exit_without_block_falls_back_to_login_shell_with_first_grade_notice() {
            let dir = tempfile::tempdir().unwrap();
            let calls_file = dir.path().join("calls");
            let shell = write_script(
                dir.path(),
                "zsh",
                &format!(
                    r#"printf '%s\n' "$*" >> '{}'
is_interactive=no
for arg in "$@"; do
    if [ "$arg" = "-i" ]; then is_interactive=yes; fi
done
{EXTRACT_MARK}
if [ "$is_interactive" = "yes" ]; then
    echo "broken profile" >&2
    exit 7
fi
printf '%s' "$mark"
printf 'PATH=/login/only/bin\0FROM_LOGIN=yes\0'
printf '%s' "$mark"
"#,
                    calls_file.display()
                ),
            );
            let result = read(&base_config(dir.path(), shell));
            assert_eq!(
                result.outcome,
                ShellEnvOutcome::FellShort {
                    grade: ShellEnvGrade::LoginFallback,
                    cause: ShellEnvCause::Exited(Some(7)),
                }
            );
            let notice = result.outcome.notice_text().unwrap();
            assert!(notice.contains("Your shell's profile didn't finish loading"));
            assert!(notice.contains("exited with code 7"));
            assert!(notice.contains("Shaman read your login environment alone"));
            let map = overlay_map(&result);
            assert_eq!(
                map.get(&OsString::from("FROM_LOGIN")),
                Some(&OsString::from("yes"))
            );
            let calls: Vec<String> = std::fs::read_to_string(&calls_file)
                .unwrap()
                .lines()
                .map(ToOwned::to_owned)
                .collect();
            assert_eq!(calls.len(), 2);
            assert!(calls[0].starts_with("-l -i -c "));
            assert!(calls[1].starts_with("-l -c "));
        }

        // Case 7: Hang -> group killed at the limit, a grandchild dies too (even one trapping
        // SIGTERM!); login shell alone asked; notice of the first grade.
        #[test]
        fn case_07_hang_kills_whole_process_group_including_grandchild_and_falls_back() {
            let dir = tempfile::tempdir().unwrap();
            let grandchild_pid_file = dir.path().join("grandchild.pid");
            let shell = write_script(
                dir.path(),
                "bash",
                &format!(
                    r#"is_interactive=no
for arg in "$@"; do
    if [ "$arg" = "-i" ]; then is_interactive=yes; fi
done
if [ "$is_interactive" = "yes" ]; then
    # Spawn a grandchild that ignores SIGTERM so SIGKILL escalation is exercised too.
    /bin/sh -c 'trap "" TERM; echo $$ > "{}"; sleep 60' &
    sleep 60
fi
{EXTRACT_MARK}
printf '%s' "$mark"
printf 'PATH=/after/hang/bin\0AFTER_HANG=yes\0'
printf '%s' "$mark"
"#,
                    grandchild_pid_file.display(),
                ),
            );
            let (result, took) = read_timing_out_past(
                &grandchild_pid_file,
                Duration::from_millis(400),
                &base_config(dir.path(), shell).with_kill_grace(Duration::from_millis(80)),
            );
            assert!(
                took < Duration::from_secs(40),
                "should not wait out sleep 60: {took:?}"
            );
            assert_eq!(
                result.outcome,
                ShellEnvOutcome::FellShort {
                    grade: ShellEnvGrade::LoginFallback,
                    cause: ShellEnvCause::TimedOut,
                }
            );
            let notice = result.outcome.notice_text().unwrap();
            assert!(notice.contains("timed out"));
            let map = overlay_map(&result);
            assert_eq!(
                map.get(&OsString::from("AFTER_HANG")),
                Some(&OsString::from("yes"))
            );

            let grandchild_pid: libc::pid_t = std::fs::read_to_string(&grandchild_pid_file)
                .unwrap()
                .trim()
                .parse()
                .unwrap();
            // SAFETY: signal 0 only probes whether the grandchild still exists.
            let rc = unsafe { libc::kill(grandchild_pid, 0) };
            assert_eq!(
                rc, -1,
                "grandchild process {grandchild_pid} must be dead after group kill"
            );
            assert_eq!(
                std::io::Error::last_os_error().raw_os_error(),
                Some(libc::ESRCH)
            );
        }

        // Case 8: Both attempts fail -> app's own environment (empty overlay); notice of the
        // second grade.
        #[test]
        fn case_08_both_attempts_fail_yields_empty_overlay_and_second_grade_notice() {
            let dir = tempfile::tempdir().unwrap();
            let shell = write_script(
                dir.path(),
                "zsh",
                r#"echo "fatal profile error" >&2
exit 3"#,
            );
            let result = read(&base_config(dir.path(), shell));
            assert!(result.overlay.is_empty());
            assert_eq!(
                result.outcome,
                ShellEnvOutcome::FellShort {
                    grade: ShellEnvGrade::Failed,
                    cause: ShellEnvCause::Exited(Some(3)),
                }
            );
            let notice = result.outcome.notice_text().unwrap();
            assert!(notice.starts_with("Shaman couldn't read your shell's environment"));
            assert!(notice.contains("exited with code 3"));
        }

        // Case 9: $SHELL names a missing file -> the passwd entry's shell is asked.
        #[test]
        fn case_09_missing_shell_env_falls_back_to_passwd_shell() {
            let dir = tempfile::tempdir().unwrap();
            let passwd_shell = write_script(
                dir.path(),
                "zsh",
                &format!(
                    r#"{EXTRACT_MARK}
printf '%s' "$mark"
printf 'PATH=/from/passwd/bin\0PASSWD_USED=yes\0'
printf '%s' "$mark"
"#
                ),
            );
            let config = base_config(dir.path(), dir.path().join("does-not-exist-zsh"))
                .with_passwd_shell(Some(passwd_shell));
            let result = read(&config);
            assert_eq!(result.outcome, ShellEnvOutcome::Clean);
            let map = overlay_map(&result);
            assert_eq!(
                map.get(&OsString::from("PASSWD_USED")),
                Some(&OsString::from("yes"))
            );
            // Also smoke-test the live OS passwd lookup returns an entry on this Unix host.
            assert!(unix::passwd_entry().is_some());
        }

        // Case 10: A shell with no arguments known -> not run; notice of the second grade.
        #[test]
        fn case_10_unsupported_shell_is_not_run_and_raises_second_grade_notice() {
            for name in ["nushell", "nu", "csh", "tcsh", "xonsh", "pwsh", "elvish"] {
                let dir = tempfile::tempdir().unwrap();
                let marker = dir.path().join("was-run");
                let shell =
                    write_script(dir.path(), name, &format!("touch '{}'", marker.display()));
                let result = read(&base_config(dir.path(), shell));
                assert!(
                    !marker.exists(),
                    "unsupported shell {name} must never be run"
                );
                assert!(result.overlay.is_empty());
                assert_eq!(
                    result.outcome,
                    ShellEnvOutcome::FellShort {
                        grade: ShellEnvGrade::Failed,
                        cause: ShellEnvCause::ShellNotSupported(Some(name.to_owned())),
                    }
                );
                let notice = result.outcome.notice_text().unwrap();
                assert!(notice.contains("shell not supported"));
            }
        }

        // Case 11: A standard stream is a terminal -> not run, no notice.
        #[test]
        fn case_11_standard_stream_is_terminal_skips_read_with_no_notice() {
            let dir = tempfile::tempdir().unwrap();
            let marker = dir.path().join("was-run");
            let shell = write_script(dir.path(), "zsh", &format!("touch '{}'", marker.display()));
            let config = base_config(dir.path(), shell).with_is_terminal(true);
            let result = read(&config);
            assert!(
                !marker.exists(),
                "shell must not run when attached to a tty"
            );
            assert!(result.overlay.is_empty());
            assert_eq!(result.outcome, ShellEnvOutcome::Skipped);
            assert_eq!(result.outcome.notice_text(), None);
        }

        // Case 14: Dropped names -> SHLVL, PWD, OLDPWD, _ and the two variables the app set are
        // absent from the overlay, and nothing else is filtered.
        #[test]
        fn case_14_dropped_names_are_filtered_and_nothing_else() {
            let dir = tempfile::tempdir().unwrap();
            let shell = write_script(
                dir.path(),
                "zsh",
                &format!(
                    r#"{EXTRACT_MARK}
printf '%s' "$mark"
printf 'PATH=/ok/bin\0'
printf 'SHLVL=4\0'
printf 'PWD=/some/dir\0'
printf 'OLDPWD=/prev/dir\0'
printf '_=/usr/bin/env\0'
printf 'SHAMAN_RESOLVING_ENVIRONMENT=1\0'
printf 'DISABLE_AUTO_UPDATE=true\0'
printf 'KEEP_ME=kept\0'
printf 'OPENAI_API_KEY=from-profile\0'
printf '%s' "$mark"
"#
                ),
            );
            let result = read(&base_config(dir.path(), shell));
            assert_eq!(result.outcome, ShellEnvOutcome::Clean);
            let map = overlay_map(&result);
            for dropped in [
                "SHLVL",
                "PWD",
                "OLDPWD",
                "_",
                "SHAMAN_RESOLVING_ENVIRONMENT",
                "DISABLE_AUTO_UPDATE",
            ] {
                assert!(
                    !map.contains_key(&OsString::from(dropped)),
                    "{dropped} must be dropped from overlay"
                );
            }
            assert_eq!(
                map.get(&OsString::from("KEEP_ME")),
                Some(&OsString::from("kept"))
            );
            assert_eq!(
                map.get(&OsString::from("OPENAI_API_KEY")),
                Some(&OsString::from("from-profile"))
            );
        }

        // Login-only shells: sh, dash, ksh are asked with `-l -c` alone (never `-i`).
        #[test]
        fn login_only_shells_are_asked_as_login_alone() {
            for name in ["sh", "dash", "ksh"] {
                let dir = tempfile::tempdir().unwrap();
                let calls_file = dir.path().join("calls");
                let shell = write_script(
                    dir.path(),
                    name,
                    &format!(
                        r#"printf '%s\n' "$*" >> '{}'
{EXTRACT_MARK}
printf '%s' "$mark"
printf 'PATH=/posix/bin\0SHELL_KIND=%s\0' '{}'
printf '%s' "$mark"
"#,
                        calls_file.display(),
                        name
                    ),
                );
                let result = read(&base_config(dir.path(), shell));
                assert_eq!(result.outcome, ShellEnvOutcome::Clean, "{name}");
                let calls = std::fs::read_to_string(&calls_file).unwrap();
                assert_eq!(calls.lines().count(), 1, "{name}: {calls}");
                assert!(calls.starts_with("-l -c "), "{name}: {calls}");
                assert!(!calls.contains(" -i "), "{name}: {calls}");
            }
        }

        // Scripted stand-in fish verifies fish uses `-l -i -c` then `-l -c` fallback even when real
        // `fish` is not installed on the host.
        #[test]
        fn stand_in_fish_uses_interactive_login_then_login_fallback() {
            let dir = tempfile::tempdir().unwrap();
            let calls_file = dir.path().join("calls");
            let shell = write_script(
                dir.path(),
                "fish",
                &format!(
                    r#"printf '%s\n' "$*" >> '{}'
for arg in "$@"; do
    if [ "$arg" = "-i" ]; then exit 1; fi
done
{EXTRACT_MARK}
printf '%s' "$mark"
printf 'PATH=/fish/login/bin\0FISH_FALLBACK=yes\0'
printf '%s' "$mark"
"#,
                    calls_file.display()
                ),
            );
            let result = read(&base_config(dir.path(), shell));
            assert_eq!(
                result.outcome,
                ShellEnvOutcome::FellShort {
                    grade: ShellEnvGrade::LoginFallback,
                    cause: ShellEnvCause::Exited(Some(1)),
                }
            );
            let calls: Vec<String> = std::fs::read_to_string(&calls_file)
                .unwrap()
                .lines()
                .map(ToOwned::to_owned)
                .collect();
            assert_eq!(calls.len(), 2);
            assert!(calls[0].starts_with("-l -i -c "));
            assert!(calls[1].starts_with("-l -c "));
        }

        // Log privacy: logs get outcome, elapsed_ms, exit status and head of stderr, NEVER a value.
        #[test]
        fn logs_record_outcome_timing_exit_and_stderr_head_but_never_a_value() {
            let secret = "SUPER_SECRET_TOKEN_987654321_DO_NOT_LOG";
            let dir = tempfile::tempdir().unwrap();
            let shell = write_script(
                dir.path(),
                "zsh",
                &format!(
                    r#"{EXTRACT_MARK}
echo "harmless stderr diagnostic" >&2
printf '%s' "$mark"
printf 'PATH=/priv/bin\0SECRET_VAR=%s\0' '{secret}'
printf '%s' "$mark"
"#,
                ),
            );
            let mut records = Vec::new();
            let result =
                unix::read_with_log_observer(&base_config(dir.path(), shell), &mut |record| {
                    records.push(record.clone());
                });
            assert_eq!(result.outcome, ShellEnvOutcome::Clean);
            let map = overlay_map(&result);
            assert_eq!(
                map.get(&OsString::from("SECRET_VAR")),
                Some(&OsString::from(secret))
            );
            assert_eq!(records.len(), 1);
            let record = &records[0];
            assert_eq!(record.outcome, "clean");
            assert_eq!(record.shell.as_deref(), Some("zsh"));
            assert_eq!(record.exit_code, Some(0));
            assert_eq!(record.variable_count, 2);
            assert_eq!(record.stderr_head, "harmless stderr diagnostic");
            let formatted = format!("{record:?}");
            assert!(
                !formatted.contains(secret),
                "secret value must never appear in logs: {formatted}"
            );
        }

        // ---- Real shell tests & startup file fixtures ----

        fn find_executable(candidates: &[&str]) -> Option<PathBuf> {
            for path in candidates {
                let candidate = Path::new(path);
                if candidate.is_file() {
                    return Some(candidate.to_owned());
                }
            }
            let path_var = std::env::var_os("PATH")?;
            let name = Path::new(candidates[0]).file_name()?;
            for dir in std::env::split_paths(&path_var) {
                let candidate = dir.join(name);
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
            None
        }

        fn bash_home_fixture(bashrc_body: &str) -> tempfile::TempDir {
            let home = tempfile::tempdir().unwrap();
            std::fs::write(
                home.path().join(".bash_profile"),
                r#"export PATH="/fixture/login/bin:$PATH"
export FIXTURE_LOGIN="from-bash-profile"
case "$-" in
  *i*) [ -f "$HOME/.bashrc" ] && . "$HOME/.bashrc" ;;
esac
"#,
            )
            .unwrap();
            std::fs::write(home.path().join(".bashrc"), bashrc_body).unwrap();
            home
        }

        /// A `ShellEnvConfig` for non-timeout real-shell tests (`bash`, `zsh`, `sh`, `fish`), with
        /// generous timeouts so parallel test load (e.g. `zsh`'s `compinit` into a fresh `ZDOTDIR`)
        /// never triggers a spurious timeout.
        fn real_shell_config(dir: &Path, shell: PathBuf) -> ShellEnvConfig {
            base_config(dir, shell)
                .with_interactive_timeout(Duration::from_secs(10))
                .with_login_timeout(Duration::from_secs(5))
        }

        fn real_bash_config(home: &Path) -> ShellEnvConfig {
            let bash = find_executable(&["/bin/bash", "/usr/bin/bash"])
                .expect("bash must be installed on macOS and Linux runners");
            real_shell_config(home, bash)
                .with_extra_env("HOME", home.as_os_str())
                .with_extra_env("BASH_ENV", "")
        }

        #[test]
        fn real_bash_reads_clean_profile_and_bashrc() {
            let home = bash_home_fixture(
                r#"export PATH="/fixture/interactive/bin:$PATH"
export FIXTURE_INTERACTIVE="from-bashrc"
"#,
            );
            let result = read(&real_bash_config(home.path()));
            assert_eq!(result.outcome, ShellEnvOutcome::Clean);
            let map = overlay_map(&result);
            assert_eq!(
                map.get(&OsString::from("FIXTURE_LOGIN")),
                Some(&OsString::from("from-bash-profile"))
            );
            assert_eq!(
                map.get(&OsString::from("FIXTURE_INTERACTIVE")),
                Some(&OsString::from("from-bashrc"))
            );
            let path = map
                .get(&OsString::from("PATH"))
                .unwrap()
                .to_string_lossy()
                .into_owned();
            assert!(path.contains("/fixture/interactive/bin"), "{path}");
            assert!(path.contains("/fixture/login/bin"), "{path}");
        }

        #[test]
        fn real_bash_fixture_slow_startup_file_times_out_and_falls_back_to_login() {
            let home = bash_home_fixture("sleep 60\nexport FIXTURE_INTERACTIVE=never\n");
            let config =
                real_bash_config(home.path()).with_interactive_timeout(Duration::from_millis(150));
            let result = read(&config);
            assert_eq!(
                result.outcome,
                ShellEnvOutcome::FellShort {
                    grade: ShellEnvGrade::LoginFallback,
                    cause: ShellEnvCause::TimedOut,
                }
            );
            let map = overlay_map(&result);
            assert_eq!(
                map.get(&OsString::from("FIXTURE_LOGIN")),
                Some(&OsString::from("from-bash-profile"))
            );
            assert!(!map.contains_key(&OsString::from("FIXTURE_INTERACTIVE")));
        }

        #[test]
        fn real_bash_fixture_prompting_startup_file_does_not_hang() {
            // Prompting file that continues after EOF on /dev/null.
            let home = bash_home_fixture(
                r#"printf "Continue? [y/N] "
read -r _answer
export AFTER_PROMPT="did-not-hang"
"#,
            );
            let result = read(&real_bash_config(home.path()));
            assert_eq!(result.outcome, ShellEnvOutcome::Clean);
            let map = overlay_map(&result);
            assert_eq!(
                map.get(&OsString::from("AFTER_PROMPT")),
                Some(&OsString::from("did-not-hang"))
            );

            // Prompting file that aborts when stdin hits EOF -> falls back cleanly to login-only.
            let home_abort = bash_home_fixture(
                r#"printf "Password: "
read -r _pw || exit 1
export AFTER_PROMPT="unreachable"
"#,
            );
            let result_abort = read(&real_bash_config(home_abort.path()));
            assert_eq!(
                result_abort.outcome,
                ShellEnvOutcome::FellShort {
                    grade: ShellEnvGrade::LoginFallback,
                    cause: ShellEnvCause::Exited(Some(1)),
                }
            );
            let map_abort = overlay_map(&result_abort);
            assert_eq!(
                map_abort.get(&OsString::from("FIXTURE_LOGIN")),
                Some(&OsString::from("from-bash-profile"))
            );
        }

        #[test]
        fn real_bash_fixture_printing_startup_file_is_clean() {
            let home = bash_home_fixture(
                r#"printf '\033[32mWelcome banner!\033[0m\nLine two\n'
echo "stderr notice from bashrc" >&2
trap 'printf "\nTrailing exit banner!\n"' EXIT
export FROM_PRINTING_BASHRC="yes"
"#,
            );
            let result = read(&real_bash_config(home.path()));
            assert_eq!(result.outcome, ShellEnvOutcome::Clean);
            let map = overlay_map(&result);
            assert_eq!(
                map.get(&OsString::from("FROM_PRINTING_BASHRC")),
                Some(&OsString::from("yes"))
            );
        }

        #[test]
        fn real_bash_fixture_multiplexer_startup_file_falls_back_cleanly() {
            // Fixture A: `.bashrc` starts a hanging multiplexer with a child process ->
            // interactive attempt is group-killed at timeout, login shell alone answers.
            let bin_dir = tempfile::tempdir().unwrap();
            let mux_child_pid = bin_dir.path().join("mux-child.pid");
            let fake_mux = write_script(
                bin_dir.path(),
                "fake-tmux",
                &format!(
                    r#"/bin/sh -c 'echo $$ > "{}"; sleep 60' &
sleep 60"#,
                    mux_child_pid.display(),
                ),
            );
            let home_hang = bash_home_fixture(&format!("exec '{}'\n", fake_mux.display()));
            let (result, _) = read_timing_out_past(
                &mux_child_pid,
                Duration::from_millis(450),
                &real_bash_config(home_hang.path()),
            );
            assert_eq!(
                result.outcome,
                ShellEnvOutcome::FellShort {
                    grade: ShellEnvGrade::LoginFallback,
                    cause: ShellEnvCause::TimedOut,
                }
            );
            let map = overlay_map(&result);
            assert_eq!(
                map.get(&OsString::from("FIXTURE_LOGIN")),
                Some(&OsString::from("from-bash-profile"))
            );
            let pid: libc::pid_t = std::fs::read_to_string(&mux_child_pid)
                .unwrap()
                .trim()
                .parse()
                .unwrap();
            // SAFETY: signal 0 probes whether the multiplexer child still exists.
            assert_eq!(unsafe { libc::kill(pid, 0) }, -1);
            assert_eq!(
                std::io::Error::last_os_error().raw_os_error(),
                Some(libc::ESRCH)
            );

            // Fixture B: `.bashrc` execs a multiplexer that exits nonzero without a tty ->
            // falls back to login-only immediately.
            let failing_mux = write_script(
                bin_dir.path(),
                "failing-tmux",
                "echo 'open terminal failed: not a terminal' >&2\nexit 1",
            );
            let home_exit = bash_home_fixture(&format!("exec '{}'\n", failing_mux.display()));
            let result_exit = read(&real_bash_config(home_exit.path()));
            assert_eq!(
                result_exit.outcome,
                ShellEnvOutcome::FellShort {
                    grade: ShellEnvGrade::LoginFallback,
                    cause: ShellEnvCause::Exited(Some(1)),
                }
            );
            let map_exit = overlay_map(&result_exit);
            assert_eq!(
                map_exit.get(&OsString::from("FIXTURE_LOGIN")),
                Some(&OsString::from("from-bash-profile"))
            );
        }

        #[test]
        fn real_sh_runs_login_only() {
            let sh = find_executable(&["/bin/sh", "/usr/bin/sh"]).expect("/bin/sh exists");
            let home = tempfile::tempdir().unwrap();
            std::fs::write(
                home.path().join(".profile"),
                "export FROM_SH_PROFILE=yes\nexport PATH=\"/fixture/sh/bin:$PATH\"\n",
            )
            .unwrap();
            let config = real_shell_config(home.path(), sh).with_extra_env("HOME", home.path());
            let result = read(&config);
            assert_eq!(result.outcome, ShellEnvOutcome::Clean);
            let map = overlay_map(&result);
            assert_eq!(
                map.get(&OsString::from("FROM_SH_PROFILE")),
                Some(&OsString::from("yes"))
            );
        }

        #[test]
        fn real_zsh_when_installed_reads_zprofile_and_zshrc() {
            let Some(zsh) = find_executable(&["/bin/zsh", "/usr/bin/zsh"]) else {
                return;
            };
            let home = tempfile::tempdir().unwrap();
            std::fs::write(
                home.path().join(".zprofile"),
                "export FROM_ZPROFILE=yes\nexport PATH=\"/fixture/zsh/login:$PATH\"\n",
            )
            .unwrap();
            std::fs::write(
                home.path().join(".zshrc"),
                "export FROM_ZSHRC=yes\nexport PATH=\"/fixture/zsh/rc:$PATH\"\n",
            )
            .unwrap();
            let config = real_shell_config(home.path(), zsh)
                .with_extra_env("HOME", home.path())
                .with_extra_env("ZDOTDIR", home.path());
            let result = read(&config);
            assert_eq!(result.outcome, ShellEnvOutcome::Clean);
            let map = overlay_map(&result);
            assert_eq!(
                map.get(&OsString::from("FROM_ZPROFILE")),
                Some(&OsString::from("yes"))
            );
            assert_eq!(
                map.get(&OsString::from("FROM_ZSHRC")),
                Some(&OsString::from("yes"))
            );
        }

        #[test]
        fn real_fish_when_installed_reads_config_fish_and_supports_login_fallback() {
            let Some(fish) = find_executable(&[
                "/opt/homebrew/bin/fish",
                "/usr/local/bin/fish",
                "/usr/bin/fish",
            ]) else {
                // `fish` is not installed on this host; scripted stand-in `fish` still runs above.
                return;
            };
            let home = tempfile::tempdir().unwrap();
            let fish_dir = home.path().join(".config").join("fish");
            std::fs::create_dir_all(&fish_dir).unwrap();
            std::fs::write(
                fish_dir.join("config.fish"),
                r#"set -gx FROM_FISH_LOGIN yes
set -gx PATH /fixture/fish/login $PATH
if status is-interactive
    set -gx FROM_FISH_INTERACTIVE yes
end
"#,
            )
            .unwrap();
            let config = real_shell_config(home.path(), fish.clone())
                .with_extra_env("HOME", home.path())
                .with_extra_env("XDG_CONFIG_HOME", home.path().join(".config"));
            let result = read(&config);
            assert_eq!(result.outcome, ShellEnvOutcome::Clean);
            let map = overlay_map(&result);
            assert_eq!(
                map.get(&OsString::from("FROM_FISH_LOGIN")),
                Some(&OsString::from("yes"))
            );
            assert_eq!(
                map.get(&OsString::from("FROM_FISH_INTERACTIVE")),
                Some(&OsString::from("yes"))
            );

            // Interactive failure in fish falls back to login-only. The file
            // has fish replaced by a shell that fails, as `exit` there ends
            // an interactive fish of some versions and not of others.
            std::fs::write(
                fish_dir.join("config.fish"),
                r#"set -gx FROM_FISH_LOGIN yes
if status is-interactive
    exec /bin/sh -c 'exit 1'
end
"#,
            )
            .unwrap();
            let fallback = read(&config);
            assert_eq!(
                fallback.outcome,
                ShellEnvOutcome::FellShort {
                    grade: ShellEnvGrade::LoginFallback,
                    cause: ShellEnvCause::Exited(Some(1)),
                }
            );
            let map = overlay_map(&fallback);
            assert_eq!(
                map.get(&OsString::from("FROM_FISH_LOGIN")),
                Some(&OsString::from("yes"))
            );
        }

        // Regression test: a detached (`setsid`) descendant (e.g. a daemonized multiplexer server)
        // holding stdout/stderr open past the timeout lives outside the shell's process group, so
        // `read()` must not hang in `stdout_handle.join()` after killing the shell's group.
        #[test]
        fn detached_setsid_descendant_holding_stdout_open_does_not_hang_past_timeout() {
            struct KillPidOnDrop(PathBuf);
            impl Drop for KillPidOnDrop {
                fn drop(&mut self) {
                    if let Ok(raw) = std::fs::read_to_string(&self.0)
                        && let Ok(pid) = raw.trim().parse::<libc::pid_t>()
                        && pid > 0
                    {
                        // SAFETY: cleanup of the detached test helper process.
                        unsafe {
                            libc::kill(pid, libc::SIGKILL);
                        }
                    }
                }
            }

            let python = find_executable(&["/usr/bin/python3", "/usr/local/bin/python3"])
                .expect("python3 is available on macOS and Linux runners");

            for (label, shell_after_spawn) in
                [("shell_hangs", "sleep 60"), ("shell_exits_early", "exit 0")]
            {
                let dir = tempfile::tempdir().unwrap();
                let pid_file = dir.path().join("detached.pid");
                let _cleanup = KillPidOnDrop(pid_file.clone());
                let shell = write_script(
                    dir.path(),
                    "bash",
                    &format!(
                        r#"is_interactive=no
for arg in "$@"; do
    if [ "$arg" = "-i" ]; then is_interactive=yes; fi
done
if [ "$is_interactive" = "yes" ]; then
    '{python}' -c 'import os, sys, time
r, w = os.pipe()
if os.fork() == 0:
    os.close(r)
    os.setsid()
    with open(sys.argv[1], "w") as f:
        f.write(str(os.getpid()))
    os.write(w, b"1")
    os.close(w)
    time.sleep(60)
else:
    os.close(w)
    os.read(r, 1)
    os.close(r)
' '{pid_file}'
    {shell_after_spawn}
fi
{EXTRACT_MARK}
printf '%s' "$mark"
printf 'PATH=/after/detached/bin\0DETACHED_FALLBACK=yes\0'
printf '%s' "$mark"
"#,
                        python = python.display(),
                        pid_file = pid_file.display(),
                        shell_after_spawn = shell_after_spawn,
                    ),
                );
                let (result, took) = read_timing_out_past(
                    &pid_file,
                    Duration::from_millis(1500),
                    &base_config(dir.path(), shell).with_kill_grace(Duration::from_millis(60)),
                );
                assert!(
                    took < Duration::from_secs(40),
                    "{label}: read() must not block on detached stdout holder: {took:?}"
                );
                assert_eq!(
                    result.outcome,
                    ShellEnvOutcome::FellShort {
                        grade: ShellEnvGrade::LoginFallback,
                        cause: ShellEnvCause::TimedOut,
                    },
                    "{label}"
                );
                let map = overlay_map(&result);
                assert_eq!(
                    map.get(&OsString::from("DETACHED_FALLBACK")),
                    Some(&OsString::from("yes")),
                    "{label}"
                );
                let detached_pid: libc::pid_t = std::fs::read_to_string(&pid_file)
                    .expect("detached descendant wrote its pid")
                    .trim()
                    .parse()
                    .unwrap();
                assert!(detached_pid > 0, "{label}");
            }
        }
    }
}
