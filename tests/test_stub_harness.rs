//! `shaman-test-stub` answers as `gh` and as Git hooks the same way on
//! Windows, macOS and Linux, so the suites that drive Shaman's `gh`
//! credential helper and its hook-running git actions can lean on it.

use std::{
    io::{BufRead as _, BufReader},
    path::Path,
    process::{Command, Output, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

use crate::support::{
    deadlines::PROGRESS_DEADLINE,
    test_stub::{
        FakeGh, HookScenario, SessionBus, TEST_STUB, sandboxed,
        shared::{GH_SCENARIO, HOOK_SCENARIO},
    },
};

/// Runs the fake `gh` with `args`, its environment as Shaman sets it.
fn gh(fake: &FakeGh, args: &[&str]) -> Output {
    sandboxed(Command::new(fake.program()).args(args))
        .output()
        .unwrap()
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

/// Waits until `done` holds, failing the test past the progress deadline.
fn eventually(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + PROGRESS_DEADLINE;
    while !done() {
        assert!(Instant::now() < deadline, "{what}");
        thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn the_fake_gh_answers_its_version_and_each_accounts_token() {
    let fake = FakeGh::new()
        .with_account("github.com", "octocat", "gho_octocat")
        .with_account("github.com", "hubot", "gho_hubot")
        .with_active("github.com", "octocat")
        .with_account("ghe.example.com", "monalisa", "gho_enterprise");

    let version = gh(&fake, &["--version"]);
    assert!(version.status.success());
    assert!(
        stdout(&version).starts_with("gh version 2.81.0 "),
        "{}",
        stdout(&version)
    );

    let active = gh(&fake, &["auth", "token", "--hostname", "github.com"]);
    assert!(active.status.success());
    assert_eq!(stdout(&active), "gho_octocat\n");
    let chosen = gh(
        &fake,
        &[
            "auth",
            "token",
            "--hostname",
            "github.com",
            "--user",
            "hubot",
        ],
    );
    assert_eq!(stdout(&chosen), "gho_hubot\n");
    let enterprise = gh(&fake, &["auth", "token", "--hostname", "ghe.example.com"]);
    assert_eq!(stdout(&enterprise), "gho_enterprise\n");

    // A configured login `gh` does not know fails, and the retry without
    // `--user` answers the active account's token.
    let missing = gh(
        &fake,
        &[
            "auth",
            "token",
            "--hostname",
            "github.com",
            "--user",
            "ghost",
        ],
    );
    assert_eq!(missing.status.code(), Some(1));
    assert_eq!(
        stderr(&missing),
        "no oauth token found for github.com account ghost\n"
    );
    assert_eq!(stdout(&missing), "");
    let retried = gh(&fake, &["auth", "token", "--hostname", "github.com"]);
    assert_eq!(stdout(&retried), "gho_octocat\n");

    let signed_out = gh(&fake, &["auth", "token", "--hostname", "other.example"]);
    assert_eq!(signed_out.status.code(), Some(1));
    assert_eq!(
        stderr(&signed_out),
        "no oauth token found for other.example\n"
    );

    let recorded = fake.calls();
    assert_eq!(recorded.len(), 7);
    assert_eq!(
        recorded[4].args,
        [
            "auth",
            "token",
            "--hostname",
            "github.com",
            "--user",
            "ghost"
        ]
    );
}

#[test]
fn the_fake_gh_reports_its_hosts_as_json_from_2_81_0_and_refuses_json_before() {
    let fake = FakeGh::new()
        .with_account("github.com", "octocat", "gho_octocat")
        .with_account("ghe.example.com", "monalisa", "gho_enterprise");
    let status = gh(&fake, &["auth", "status", "--json", "hosts"]);
    assert!(status.status.success(), "{}", stderr(&status));
    let status: serde_json::Value = serde_json::from_slice(&status.stdout).unwrap();
    assert_eq!(status["hosts"]["github.com"][0]["login"], "octocat");
    assert_eq!(status["hosts"]["github.com"][0]["active"], true);
    assert_eq!(status["hosts"]["ghe.example.com"][0]["login"], "monalisa");

    let old =
        FakeGh::new()
            .with_version("2.80.1")
            .with_account("github.com", "octocat", "gho_octocat");
    let refused = gh(&old, &["auth", "status", "--json", "hosts"]);
    assert_eq!(refused.status.code(), Some(1));
    assert!(
        stderr(&refused).starts_with("unknown flag: --json"),
        "{}",
        stderr(&refused)
    );
    assert!(stdout(&gh(&old, &["--version"])).starts_with("gh version 2.80.1 "));
    // Plain `gh auth token` still answers on an old `gh`.
    assert_eq!(
        stdout(&gh(&old, &["auth", "token", "--hostname", "github.com"])),
        "gho_octocat\n"
    );

    let scripted = FakeGh::new().with_status_json("{\"hosts\":{}}\n");
    assert_eq!(
        stdout(&gh(&scripted, &["auth", "status", "--json", "hosts"])),
        "{\"hosts\":{}}\n"
    );
}

#[test]
fn the_fake_gh_records_the_environment_each_call_ran_in() {
    let fake = FakeGh::new().with_account("github.com", "octocat", "gho_octocat");
    gh(&fake, &["--version"]);
    Command::new(fake.program())
        .arg("--version")
        .env("GH_DEBUG", "api")
        .env("GH_ENTERPRISE_TOKEN", "leaked")
        .env_remove("GH_PROMPT_DISABLED")
        .output()
        .unwrap();

    let calls = fake.calls();
    assert_eq!(calls.len(), 2);
    assert_eq!(
        calls[0].sandbox_violations(SessionBus::Guarded),
        Vec::<String>::new()
    );
    assert_eq!(calls[0].env("GH_PROMPT_DISABLED"), Some("1"));
    assert_eq!(calls[0].env("GH_DEBUG"), None);
    let violations = calls[1].sandbox_violations(SessionBus::Own);
    assert!(
        violations.contains(&"GH_PROMPT_DISABLED is None, not \"1\"".to_owned()),
        "{violations:?}"
    );
    assert!(violations.contains(&"GH_DEBUG is set, to \"api\"".to_owned()));
    assert!(violations.contains(&"GH_ENTERPRISE_TOKEN is set, to \"leaked\"".to_owned()));
}

/// Found on a `PATH` by the name `gh`, as Shaman finds the real one, on
/// every platform.
#[test]
fn the_fake_gh_is_found_on_a_path_as_gh() {
    let fake = FakeGh::new().with_account("github.com", "octocat", "gho_octocat");
    let path = std::env::join_paths([fake.directory()]).unwrap();
    let found = sandboxed(
        Command::new("gh")
            .args(["auth", "token"])
            .env("PATH", &path),
    )
    .output()
    .unwrap();
    assert!(found.status.success(), "{}", stderr(&found));
    assert_eq!(stdout(&found), "gho_octocat\n");

    // Run by its own name, it answers as `gh` when told to.
    let named = Command::new(TEST_STUB)
        .args(["gh", "auth", "token"])
        .env(GH_SCENARIO, fake.directory())
        .output()
        .unwrap();
    assert_eq!(stdout(&named), "gho_octocat\n");
}

/// Calls held at once are counted, so a test can hold Shaman to its cap on
/// `gh` processes.
#[test]
fn the_fake_gh_counts_how_many_calls_run_at_once() {
    let fake = FakeGh::new().with_account("github.com", "octocat", "gho_octocat");
    gh(&fake, &["--version"]);
    gh(&fake, &["--version"]);
    assert_eq!(fake.peak_concurrency(), 1, "calls one after another");

    let held = fake.hold();
    let mut children = (0..3)
        .map(|_| {
            sandboxed(Command::new(fake.program()).args(["auth", "token"]))
                .stdout(Stdio::piped())
                .spawn()
                .unwrap()
        })
        .collect::<Vec<_>>();
    eventually("three held calls run at once", || fake.running() == 3);
    drop(held);
    for child in children.drain(..) {
        let output = child.wait_with_output().unwrap();
        assert_eq!(stdout(&output), "gho_octocat\n");
    }
    assert_eq!(fake.peak_concurrency(), 3);
    assert_eq!(fake.running(), 0, "every call has ended");
}

/// A slow `gh` answers late, and a held one not at all until killed, as a
/// call that times out is.
#[test]
fn the_fake_gh_answers_late_or_not_until_killed() {
    let slow = FakeGh::new().with_delay(Duration::from_millis(150));
    let started = Instant::now();
    assert!(gh(&slow, &["--version"]).status.success());
    assert!(started.elapsed() >= Duration::from_millis(150));

    let stuck = FakeGh::new();
    let _held = stuck.hold();
    let mut child = sandboxed(Command::new(stuck.program()).arg("--version"))
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    eventually("the held call starts", || stuck.running() == 1);
    thread::sleep(Duration::from_millis(50));
    assert!(
        child.try_wait().unwrap().is_none(),
        "a held call answers nothing"
    );
    child.kill().unwrap();
    assert!(!child.wait().unwrap().success());
}

/// Runs `git` in `repository`, its configuration the test's own and its
/// hooks the scenario's.
fn git(repository: &Path, hooks: &HookScenario, args: &[&str]) -> Command {
    let mut command = Command::new("git");
    command
        .arg("-C")
        .arg(repository)
        .arg("-c")
        .arg(format!("core.hooksPath={}", hooks.hooks_path().display()))
        .args(["-c", "commit.gpgsign=false"])
        .args(args)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", repository.join(".test-gitconfig"))
        .env("GIT_AUTHOR_NAME", "Shaman Test")
        .env("GIT_AUTHOR_EMAIL", "shaman@example.invalid")
        .env("GIT_COMMITTER_NAME", "Shaman Test")
        .env("GIT_COMMITTER_EMAIL", "shaman@example.invalid");
    command
}

/// A repository with a file staged to commit.
fn staged_repository(hooks: &HookScenario) -> tempfile::TempDir {
    let repository = tempfile::tempdir().unwrap();
    let ok = |output: Output| assert!(output.status.success(), "{}", stderr(&output));
    ok(git(repository.path(), hooks, &["init", "-b", "main"])
        .output()
        .unwrap());
    std::fs::write(repository.path().join("file.txt"), "contents\n").unwrap();
    ok(git(repository.path(), hooks, &["add", "file.txt"])
        .output()
        .unwrap());
    repository
}

/// A pre-commit hook that fails fails the real `git commit` it guards, its
/// output, stdout and stderr alike, passed on.
#[test]
fn a_failing_pre_commit_hook_fails_a_real_commit_and_passes_its_output_on() {
    let hooks = HookScenario::new();
    hooks.steps(
        "pre-commit",
        &["out checking style", "err style is off", "exit 3"],
    );
    let repository = staged_repository(&hooks);

    let committed = git(repository.path(), &hooks, &["commit", "-m", "change"])
        .output()
        .unwrap();
    assert!(!committed.status.success());
    let said = format!("{}{}", stdout(&committed), stderr(&committed));
    assert!(said.contains("checking style"), "{said}");
    assert!(said.contains("style is off"), "{said}");
    assert_eq!(hooks.runs("pre-commit").len(), 1);
    let head = git(
        repository.path(),
        &hooks,
        &["rev-parse", "--verify", "HEAD"],
    )
    .output()
    .unwrap();
    assert!(!head.status.success(), "nothing was committed");

    hooks.steps("pre-commit", &["out all clear"]);
    let committed = git(repository.path(), &hooks, &["commit", "-m", "change"])
        .output()
        .unwrap();
    assert!(committed.status.success(), "{}", stderr(&committed));
}

/// A hook's output reaches whoever runs Git as the hook writes it, not
/// once it ends.
#[test]
fn a_hooks_output_streams_as_it_is_written() {
    let hooks = HookScenario::new();
    hooks.steps(
        "pre-commit",
        &["out first chunk", "wait go", "err second chunk", "exit 0"],
    );
    let repository = staged_repository(&hooks);
    // Git passes a pre-commit hook's stdout on to its own stderr.
    let mut committing = git(repository.path(), &hooks, &["commit", "-m", "change"])
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let (lines, read) = mpsc::channel();
    let stderr = committing.stderr.take().unwrap();
    thread::spawn(move || {
        for line in BufReader::new(stderr).lines() {
            let _ = lines.send(line.unwrap());
        }
    });

    let first = read.recv_timeout(PROGRESS_DEADLINE).unwrap();
    assert_eq!(first, "first chunk");
    assert!(
        committing.try_wait().unwrap().is_none(),
        "the hook is still running"
    );
    hooks.touch("go");
    let second = read.recv_timeout(PROGRESS_DEADLINE).unwrap();
    assert_eq!(second, "second chunk");
    assert!(committing.wait().unwrap().success());
}

/// A hook that blocks runs until it is killed, or until its test lets go
/// of it, so a timeout or a cancel can be exercised on every platform.
#[test]
fn a_blocking_hook_runs_until_killed_or_abandoned() {
    let hooks = HookScenario::new();
    hooks.steps("pre-commit", &["touch started", "block"]);

    let mut hook = Command::new(TEST_STUB)
        .args(["hook", "pre-commit"])
        .env(HOOK_SCENARIO, hooks.scenario())
        .spawn()
        .unwrap();
    eventually("the hook starts", || hooks.holds("started"));
    thread::sleep(Duration::from_millis(50));
    assert!(hook.try_wait().unwrap().is_none(), "the hook blocks");
    hook.kill().unwrap();
    assert!(!hook.wait().unwrap().success());

    let repository = staged_repository(&hooks);
    std::fs::remove_file(hooks.scenario().join("started")).unwrap();
    let mut committing = git(repository.path(), &hooks, &["commit", "-m", "change"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    eventually("the hook starts under git", || hooks.holds("started"));
    assert!(committing.try_wait().unwrap().is_none(), "git waits on it");
    hooks.abandon();
    let status = committing.wait().unwrap();
    assert!(!status.success(), "an abandoned hook fails its commit");
}

/// A pre-push hook reads what Git pushes on its stdin, and refusing it
/// refuses the push.
#[test]
fn a_pre_push_hook_reads_the_refs_pushed_and_can_refuse_them() {
    let hooks = HookScenario::new();
    let repository = staged_repository(&hooks);
    let ok = |output: Output| assert!(output.status.success(), "{}", stderr(&output));
    ok(git(repository.path(), &hooks, &["commit", "-m", "change"])
        .output()
        .unwrap());
    let remote = tempfile::tempdir().unwrap();
    ok(
        git(remote.path(), &hooks, &["init", "--bare", "-b", "main"])
            .output()
            .unwrap(),
    );
    let remote_url = remote.path().to_string_lossy().into_owned();
    ok(git(
        repository.path(),
        &hooks,
        &["remote", "add", "origin", &remote_url],
    )
    .output()
    .unwrap());

    hooks.steps(
        "pre-push",
        &["stdin pushed", "err refusing the push", "exit 1"],
    );
    let pushed = git(repository.path(), &hooks, &["push", "origin", "main"])
        .output()
        .unwrap();
    assert!(!pushed.status.success());
    assert!(
        stderr(&pushed).contains("refusing the push"),
        "{}",
        stderr(&pushed)
    );
    assert!(
        hooks.read("pushed").starts_with("refs/heads/main "),
        "{}",
        hooks.read("pushed")
    );
    assert_eq!(hooks.runs("pre-push"), [format!("origin {remote_url}")]);
    let remote_head = git(remote.path(), &hooks, &["rev-parse", "--verify", "main"])
        .output()
        .unwrap();
    assert!(!remote_head.status.success(), "nothing was pushed");

    hooks.steps("pre-push", &["stdin pushed"]);
    ok(git(repository.path(), &hooks, &["push", "origin", "main"])
        .output()
        .unwrap());
}

/// An argument is read back as it was given, backslashes and line breaks
/// alike: a Windows path among them.
#[test]
fn the_fake_gh_records_arguments_as_they_were_given() {
    let fake = FakeGh::new();
    let given = [
        r"C:\new\task",
        "two\nlines",
        r"ends with \",
        r"\\server\n",
        "carriage\r",
        "crlf\r\nline",
        r"escaped \r",
    ];
    gh(&fake, &given);
    assert_eq!(fake.calls()[0].args, given);
}

/// A call killed while it runs — at a timeout, say — is not counted as
/// under way once it is gone, nor by any call after it.
#[test]
fn a_killed_gh_call_is_not_counted_as_running() {
    let fake = FakeGh::new();
    let held = fake.hold();
    let mut killed = sandboxed(Command::new(fake.program()).arg("--version"))
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    eventually("the held call is under way and recorded", || {
        fake.running() == 1 && fake.calls().len() == 1
    });
    killed.kill().unwrap();
    killed.wait().unwrap();
    eventually("the killed call is not counted", || fake.running() == 0);
    drop(held);

    assert!(gh(&fake, &["--version"]).status.success());
    let calls = fake.calls();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[1].concurrent, 1, "the lone call ran alone");
    assert_eq!(fake.running(), 0);
}

/// A marker a killed call left is counted as nothing and cleared, though
/// another count is probing it at the same moment: probes never take each
/// other for a live call.
#[test]
fn a_stale_marker_is_not_counted_while_another_count_probes_it() {
    let fake = FakeGh::new();
    let running = fake.directory().join("running");
    std::fs::create_dir_all(&running).unwrap();
    let stale = running.join("4294967295");
    std::fs::write(&stale, "").unwrap();

    let other_probe = std::fs::File::open(&stale).unwrap();
    other_probe.try_lock_shared().unwrap();
    assert_eq!(fake.running(), 0, "a probe is no live call");
    drop(other_probe);
    eventually("the stale marker is cleared", || !stale.exists());
}
