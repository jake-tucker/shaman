//! `shaman-test-stub`: one program, built with Shaman and with nothing but
//! the standard library, that tests run in place of programs Shaman runs, the
//! same way on Windows, macOS and Linux. Tests find it at
//! `env!("CARGO_BIN_EXE_shaman-test-stub")`; release builds never build it
//! (`--bin shaman`).
//!
//! It answers as one of two programs:
//!
//! - **`gh`**, the GitHub CLI, where it is run by a name whose stem is `gh` —
//!   a copy of it a test makes, which can stand on a `PATH` — or as
//!   `shaman-test-stub gh <args>`. It answers `gh --version`,
//!   `gh auth token --hostname <host> [--user <login>]` and
//!   `gh auth status [--json hosts]` from a scenario directory: the one
//!   `SHAMAN_TEST_STUB_GH` names, or else the directory it is run from.
//! - **`hook <name>`**, a Git hook, run by a two-line `#!/bin/sh` trampoline in
//!   a `core.hooksPath` directory, which names its scenario directory in
//!   `SHAMAN_TEST_STUB_HOOKS`, running the steps `<name>.steps` there lists.
//!
//! What either waits on it stops waiting on, exiting with status 1, once its
//! scenario directory is gone, so nothing a test left running outlives the
//! test by more than a poll.
//!
//! # A `gh` scenario
//!
//! - `version`: the version it says it is, `2.81.0` where absent. Below
//!   2.81.0 it refuses `--json` as an unknown flag, as `gh` did.
//! - `accounts/<host>/<login>`: the token of each account it is logged in to;
//!   `accounts/<host>/.active` names the host's active account, the first by
//!   name where absent.
//! - `status.json`: what `gh auth status --json hosts` answers in place of
//!   what the accounts make.
//! - `delay-ms`: how long it waits before answering anything.
//! - `hold`: while this is there, it answers nothing.
//!
//! Each call is recorded as `calls/<start>-<pid>.call`: a line `arg <arg>` for
//! each argument, `env <NAME>=<value>` or `env <NAME>` unset for each variable
//! a `gh` subprocess's environment is checked for, and `concurrent <n>`, how
//! many calls were under way as it started, itself included.
//!
//! # A hook scenario
//!
//! `<name>.steps` holds one step a line, run in order; each run of the hook is
//! recorded as a line of its arguments in `<name>.ran`:
//!
//! - `out <text>` / `err <text>`: writes the line to stdout or stderr, at once.
//! - `sleep <ms>`: waits that long.
//! - `wait <file>`: waits until the scenario holds `<file>`.
//! - `touch <file>`: makes `<file>` in the scenario.
//! - `stdin <file>`: copies what it is given on stdin into `<file>`.
//! - `block`: waits until it is killed.
//! - `exit <code>`: exits with `<code>`; a hook running out of steps exits 0.

use std::{
    env,
    ffi::OsString,
    fs,
    io::{self, Read as _, Write as _},
    path::{Path, PathBuf},
    process::ExitCode,
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

/// Names the scenario directory of `gh`, where it is not the one `gh` is run
/// from.
const GH_SCENARIO: &str = "SHAMAN_TEST_STUB_GH";
/// Names the scenario directory of a hook.
const HOOK_SCENARIO: &str = "SHAMAN_TEST_STUB_HOOKS";
/// The version `gh` says it is where its scenario names none.
const DEFAULT_GH_VERSION: &str = "2.81.0";
/// The first version of `gh` that takes `gh auth status --json`.
const GH_JSON_SINCE: (u32, u32, u32) = (2, 81, 0);
/// What a `gh` call records of its environment.
const RECORDED_ENV: &[&str] = &[
    "GH_PROMPT_DISABLED",
    "GH_DEBUG",
    "GH_TOKEN",
    "GITHUB_TOKEN",
    "GH_ENTERPRISE_TOKEN",
    "GITHUB_ENTERPRISE_TOKEN",
    "GH_HOST",
    "DBUS_SESSION_BUS_ADDRESS",
];
/// How often anything waiting looks again.
const POLL: Duration = Duration::from_millis(10);

fn main() -> ExitCode {
    let mut args = env::args_os().skip(1).collect::<Vec<_>>();
    let program = env::args_os().next().map(PathBuf::from).unwrap_or_default();
    if program
        .file_stem()
        .is_some_and(|stem| stem.eq_ignore_ascii_case("gh"))
    {
        return gh(args);
    }
    if args.is_empty() {
        return usage();
    }
    match args.remove(0).to_str() {
        Some("gh") => gh(args),
        Some("hook") if !args.is_empty() => {
            let name = args.remove(0);
            hook(&name.to_string_lossy(), args)
        }
        _ => usage(),
    }
}

fn usage() -> ExitCode {
    eprintln!("usage: shaman-test-stub gh <args>... | shaman-test-stub hook <name> <args>...");
    ExitCode::from(2)
}

/// Exits with status 1, as anything waiting does once its scenario is gone.
fn abandoned(scenario: &Path) -> ! {
    eprintln!("shaman-test-stub: the scenario {scenario:?} is gone");
    std::process::exit(1)
}

/// Waits until `done` holds, or exits once `scenario` is gone.
fn wait_until(scenario: &Path, mut done: impl FnMut() -> bool) {
    while !done() {
        if !scenario.is_dir() {
            abandoned(scenario);
        }
        thread::sleep(POLL);
    }
}

// ---------------------------------------------------------------------------
// gh
// ---------------------------------------------------------------------------

fn gh(args: Vec<OsString>) -> ExitCode {
    let scenario = match env::var_os(GH_SCENARIO) {
        Some(scenario) => PathBuf::from(scenario),
        None => match env::current_exe() {
            Ok(exe) => exe.parent().map(Path::to_path_buf).unwrap_or_default(),
            Err(error) => {
                eprintln!("shaman-test-stub: no scenario: {error}");
                return ExitCode::from(2);
            }
        },
    };
    let args = args
        .into_iter()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    let running = scenario.join("running");
    let _ = fs::create_dir_all(&running);
    let marker = running.join(std::process::id().to_string());
    let _ = fs::write(&marker, "");
    let concurrent = fs::read_dir(&running).map_or(1, |entries| entries.count());
    record_call(&scenario, &args, concurrent);

    if let Some(delay) = read_number(&scenario.join("delay-ms")) {
        thread::sleep(Duration::from_millis(delay));
    }
    let hold = scenario.join("hold");
    wait_until(&scenario, || !hold.exists());

    let answered = answer_gh(&scenario, &args);
    let _ = fs::remove_file(&marker);
    answered
}

/// Records the call `args`, one of `concurrent` under way, written whole
/// before it is named, so nothing reads half of it.
fn record_call(scenario: &Path, args: &[String], concurrent: usize) {
    let calls = scenario.join("calls");
    let _ = fs::create_dir_all(&calls);
    let mut record = String::new();
    for arg in args {
        record.push_str(&format!("arg {}\n", one_line(arg)));
    }
    for name in RECORDED_ENV {
        match env::var(name) {
            Ok(value) => record.push_str(&format!("env {name}={}\n", one_line(&value))),
            Err(_) => record.push_str(&format!("env {name}\n")),
        }
    }
    record.push_str(&format!("concurrent {concurrent}\n"));
    let started = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let name = format!("{started:032}-{}", std::process::id());
    let writing = calls.join(format!("{name}.writing"));
    if fs::write(&writing, record).is_ok() {
        let _ = fs::rename(&writing, calls.join(format!("{name}.call")));
    }
}

/// `text` on one line, its line breaks escaped.
fn one_line(text: &str) -> String {
    text.replace('\\', "\\\\").replace('\n', "\\n")
}

fn read_number(path: &Path) -> Option<u64> {
    fs::read_to_string(path).ok()?.trim().parse().ok()
}

fn answer_gh(scenario: &Path, args: &[String]) -> ExitCode {
    let version = fs::read_to_string(scenario.join("version"))
        .map(|version| version.trim().to_owned())
        .unwrap_or_else(|_| DEFAULT_GH_VERSION.to_owned());
    let words = args.iter().map(String::as_str).collect::<Vec<_>>();
    match words.as_slice() {
        ["--version"] | ["version"] => {
            println!("gh version {version} (2025-01-01)");
            println!("https://github.com/cli/cli/releases/tag/v{version}");
            ExitCode::SUCCESS
        }
        ["auth", "token", rest @ ..] => auth_token(scenario, rest),
        ["auth", "status", rest @ ..] => {
            if rest.contains(&"--json") && !takes_json(&version) {
                eprintln!("unknown flag: --json\n\nUsage:  gh auth status [flags]");
                return ExitCode::from(1);
            }
            auth_status(scenario, rest)
        }
        _ => {
            eprintln!("unknown command {:?} for \"gh\"", words.join(" "));
            ExitCode::from(1)
        }
    }
}

/// Whether `gh` of `version` takes `--json` for `gh auth status`.
fn takes_json(version: &str) -> bool {
    let mut parts = version
        .split(|part: char| !part.is_ascii_digit())
        .filter(|part| !part.is_empty())
        .map(|part| part.parse::<u32>().unwrap_or(0));
    let parsed = (
        parts.next().unwrap_or(0),
        parts.next().unwrap_or(0),
        parts.next().unwrap_or(0),
    );
    parsed >= GH_JSON_SINCE
}

/// The value of the flag `flag` in `args`, as `--flag value` or
/// `--flag=value`.
fn flag<'a>(args: &[&'a str], flag: &str) -> Option<&'a str> {
    let joined = format!("{flag}=");
    args.iter().enumerate().find_map(|(at, arg)| {
        if *arg == flag {
            args.get(at + 1).copied()
        } else {
            arg.strip_prefix(joined.as_str())
        }
    })
}

/// The accounts `gh` is logged in to on `host`, by login, the active one
/// first.
fn accounts(scenario: &Path, host: &str) -> Vec<String> {
    let directory = scenario.join("accounts").join(host);
    let mut logins = fs::read_dir(&directory)
        .map(|entries| {
            entries
                .filter_map(Result::ok)
                .filter_map(|entry| entry.file_name().into_string().ok())
                .filter(|login| !login.starts_with('.'))
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    logins.sort();
    if let Ok(active) = fs::read_to_string(directory.join(".active")) {
        let active = active.trim();
        if let Some(at) = logins.iter().position(|login| login == active) {
            let active = logins.remove(at);
            logins.insert(0, active);
        }
    }
    logins
}

fn token_of(scenario: &Path, host: &str, login: &str) -> Option<String> {
    fs::read_to_string(scenario.join("accounts").join(host).join(login))
        .ok()
        .map(|token| token.trim().to_owned())
}

fn auth_token(scenario: &Path, args: &[&str]) -> ExitCode {
    let host = flag(args, "--hostname")
        .or_else(|| flag(args, "-h"))
        .unwrap_or("github.com");
    let login = match flag(args, "--user").or_else(|| flag(args, "-u")) {
        Some(user) => user.to_owned(),
        None => match accounts(scenario, host).into_iter().next() {
            Some(active) => active,
            None => {
                eprintln!("no oauth token found for {host}");
                return ExitCode::from(1);
            }
        },
    };
    match token_of(scenario, host, &login) {
        Some(token) => {
            println!("{token}");
            ExitCode::SUCCESS
        }
        None => {
            eprintln!("no oauth token found for {host} account {login}");
            ExitCode::from(1)
        }
    }
}

/// The hosts `gh` is logged in to, by name.
fn hosts(scenario: &Path) -> Vec<String> {
    let mut hosts = fs::read_dir(scenario.join("accounts"))
        .map(|entries| {
            entries
                .filter_map(Result::ok)
                .filter_map(|entry| entry.file_name().into_string().ok())
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    hosts.sort();
    hosts
}

fn auth_status(scenario: &Path, args: &[&str]) -> ExitCode {
    if args.contains(&"--json") {
        if let Ok(status) = fs::read_to_string(scenario.join("status.json")) {
            print!("{status}");
            return ExitCode::SUCCESS;
        }
        let hosts = hosts(scenario)
            .iter()
            .map(|host| {
                let accounts = accounts(scenario, host)
                    .iter()
                    .enumerate()
                    .map(|(at, login)| {
                        format!(
                            "{{\"state\":\"success\",\"active\":{},\"host\":{},\"login\":{},\
                             \"tokenSource\":\"keyring\",\"scopes\":\"repo, read:org\",\
                             \"gitProtocol\":\"https\"}}",
                            at == 0,
                            json_string(host),
                            json_string(login)
                        )
                    })
                    .collect::<Vec<_>>()
                    .join(",");
                format!("{}:[{accounts}]", json_string(host))
            })
            .collect::<Vec<_>>()
            .join(",");
        println!("{{\"hosts\":{{{hosts}}}}}");
        return ExitCode::SUCCESS;
    }
    let hosts = hosts(scenario);
    if hosts.is_empty() {
        eprintln!("You are not logged into any GitHub hosts. To log in, run: gh auth login");
        return ExitCode::from(1);
    }
    for host in hosts {
        println!("{host}");
        for (at, login) in accounts(scenario, &host).iter().enumerate() {
            println!("  ✓ Logged in to {host} account {login} (keyring)");
            println!("  - Active account: {}", at == 0);
        }
    }
    ExitCode::SUCCESS
}

/// `text` as a JSON string.
fn json_string(text: &str) -> String {
    let mut quoted = String::from("\"");
    for character in text.chars() {
        match character {
            '"' => quoted.push_str("\\\""),
            '\\' => quoted.push_str("\\\\"),
            control if control < ' ' => quoted.push_str(&format!("\\u{:04x}", control as u32)),
            other => quoted.push(other),
        }
    }
    quoted.push('"');
    quoted
}

// ---------------------------------------------------------------------------
// hook
// ---------------------------------------------------------------------------

fn hook(name: &str, args: Vec<OsString>) -> ExitCode {
    let Some(scenario) = env::var_os(HOOK_SCENARIO).map(PathBuf::from) else {
        eprintln!("shaman-test-stub: {HOOK_SCENARIO} names no scenario for the hook {name}");
        return ExitCode::from(2);
    };
    let ran = args
        .iter()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join(" ");
    if let Ok(mut log) = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(scenario.join(format!("{name}.ran")))
    {
        let _ = writeln!(log, "{ran}");
    }
    let steps = fs::read_to_string(scenario.join(format!("{name}.steps"))).unwrap_or_default();
    for step in steps.lines() {
        let (verb, rest) = step.split_once(' ').unwrap_or((step, ""));
        match verb {
            "" => {}
            "out" => {
                let mut stdout = io::stdout().lock();
                let _ = writeln!(stdout, "{rest}");
                let _ = stdout.flush();
            }
            "err" => {
                let mut stderr = io::stderr().lock();
                let _ = writeln!(stderr, "{rest}");
                let _ = stderr.flush();
            }
            "sleep" => thread::sleep(Duration::from_millis(rest.trim().parse().unwrap_or(0))),
            "wait" => {
                let gate = scenario.join(rest.trim());
                wait_until(&scenario, || gate.exists());
            }
            "touch" => {
                let _ = fs::write(scenario.join(rest.trim()), "");
            }
            "stdin" => {
                let mut given = Vec::new();
                let _ = io::stdin().read_to_end(&mut given);
                let _ = fs::write(scenario.join(rest.trim()), given);
            }
            "block" => wait_until(&scenario, || false),
            "exit" => return ExitCode::from(rest.trim().parse::<u8>().unwrap_or(1)),
            unknown => {
                eprintln!("shaman-test-stub: the hook {name} has no step {unknown:?}");
                return ExitCode::from(2);
            }
        }
    }
    ExitCode::SUCCESS
}
