//! What an action leaves alone: whatever was staged where no commit is made, a
//! commit somebody else made meanwhile, what a hook has begun and may put
//! away, and the Repository itself where a change is only read.

use std::time::Duration;

use serde_json::{Value, json};
use shaman::protocol::{
    GIT_GENERATE_COMMIT_MESSAGE_PATH, GIT_GENERATE_PR_DRAFT_PATH, GIT_STACKED_ACTIONS_PATH,
    GeneratedCommitMessage, GeneratedPullRequestDraft, GitActionErrorKind, GitActionEventKind,
    ProviderUnavailability, PullRequestLinkSource,
};

use super::{
    copy::written,
    fixture::{Served, Setup, UserClone, open_on, reads_open, selection, spelled},
};

/// Has this process have no console, as a Server in the background has none:
/// what it runs is then reached by the console it is given of its own. Each
/// test is a process of its own, so no other is told.
fn without_a_console() {
    #[cfg(windows)]
    {
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn FreeConsole() -> i32;
        }
        // SAFETY: it takes nothing, and fails where there is none to free.
        unsafe { FreeConsole() };
    }
}

/// Stages one version of `README.md` and writes another, so what is staged and
/// what is not differ.
fn partly_staged(clone: &UserClone) -> String {
    clone.write("README.md", "staged\n");
    clone.git(&clone.main, &["add", "README.md"]);
    clone.write("README.md", "staged\nand not\n");
    clone.write("new.txt", "new\n");
    staged(clone)
}

fn staged(clone: &UserClone) -> String {
    clone.git(&clone.main, &["diff", "--cached"])
}

fn commit(clone: &UserClone) -> Value {
    json!({ "directory": clone.main, "action": "commit", "commit_message": "Improve" })
}

#[tokio::test]
async fn a_commit_refused_or_cancelled_leaves_what_was_staged_as_it_was() {
    let clone = UserClone::new();
    let served = Served::start(&clone).await;
    let before = partly_staged(&clone);
    clone.hooks.steps("pre-commit", &["exit 1"]);

    let ran = served.run(commit(&clone)).await;

    assert_eq!(ran.error().kind, GitActionErrorKind::HookFailed);
    assert_eq!(staged(&clone), before);
    assert_eq!(clone.status(), "MM README.md\n?? new.txt");

    clone
        .hooks
        .steps("pre-commit", &["out waiting", "wait release"]);
    let action = served.begin(commit(&clone)).await;
    let mut following = served.follow(action, None).await;
    following
        .until(|event| matches!(event, GitActionEventKind::HookOutput { .. }))
        .await;
    assert_eq!(staged(&clone), before, "nor while its hooks run");
    served.cancel(action).await;
    following.through().await;
    assert_eq!(staged(&clone), before);

    clone.hooks.steps("pre-commit", &[]);
    let made = served.run(commit(&clone)).await.finished().commit.unwrap();
    assert_eq!(made.index_problem, None);
    assert_eq!(clone.status(), "");
    assert_eq!(
        clone.git(&clone.main, &["show", "HEAD:README.md"]),
        "staged\nand not"
    );
}

#[tokio::test]
async fn what_a_hook_stages_is_committed_and_so_is_what_was_staged_though_ignored() {
    let clone = UserClone::new();
    let served = Served::start(&clone).await;
    clone.commit(".gitignore", "*.log");
    clone.write("kept.log", "on purpose\n");
    clone.git(&clone.main, &["add", "--force", "kept.log"]);
    clone.write("README.md", "improved\n");
    // Staged, and then put back as it was: none of the commit, and no longer
    // to be staged once everything is.
    clone.write(".gitignore", "*.tmp");
    clone.git(&clone.main, &["add", ".gitignore"]);
    clone.write(".gitignore", "*.log");
    clone.sh_hook(
        "pre-commit",
        "echo generated > generated.txt\ngit add generated.txt",
    );

    served.run(commit(&clone)).await.finished();

    assert_eq!(
        clone.committed(),
        ["README.md", "generated.txt", "kept.log"]
    );
    assert_eq!(clone.status(), "");
}

#[tokio::test]
async fn an_index_that_could_not_follow_the_commit_is_told_of_with_what_to_run() {
    let clone = UserClone::new();
    let served = Served::start(&clone).await;
    clone.write("README.md", "improved\n");
    // Another Git, as far as anyone can tell, holds the index from here on.
    clone.sh_hook("post-commit", "touch .git/index.lock");

    let made = served.run(commit(&clone)).await.finished().commit.unwrap();

    assert_eq!(made.sha, clone.head());
    let problem = made.index_problem.expect("it says so");
    assert!(
        problem.contains("run `git reset` in ") && problem.contains("index.lock"),
        "{problem}"
    );
    std::fs::remove_file(clone.main.join(".git/index.lock")).unwrap();
    assert_ne!(clone.status(), "", "it reads as though undone till then");
    clone.git(&clone.main, &["reset", "--quiet"]);
    assert_eq!(clone.status(), "");
}

#[tokio::test]
async fn a_commit_somebody_makes_while_the_hooks_run_is_never_undone() {
    let clone = UserClone::new();
    let served = Served::start(&clone).await;
    clone.write("README.md", "improved\n");
    clone.sh_hook(
        "pre-commit",
        "unset GIT_INDEX_FILE\necho theirs > theirs.txt\ngit add theirs.txt\n\
         git -c core.hooksPath=/shaman-no-hooks commit --quiet -m theirs",
    );

    let ran = served.run(commit(&clone)).await;

    assert_eq!(
        ran.error().kind,
        GitActionErrorKind::WorktreeMoved,
        "{:?}",
        ran.error()
    );
    assert_eq!(
        clone.git(&clone.main, &["log", "-1", "--format=%s"]),
        "theirs"
    );
    assert_eq!(clone.committed(), ["theirs.txt"]);
    assert_eq!(clone.status(), " M README.md");
}

/// Commits a note of its own once a commit is made, from the index that commit
/// was staged in, as Git hands it on.
const NOTES: &str = "[ -e .git/noted ] && exit 0\ntouch .git/noted\n\
                     echo note > note.txt\ngit add note.txt\ngit commit --quiet -m note";

fn subjects(clone: &UserClone) -> String {
    clone.git(&clone.main, &["log", "--format=%s"])
}

/// What a hook commits once the commit is made stands on it, whatever other
/// hooks made of that commit, and the index follows both.
#[tokio::test]
async fn a_commit_its_own_hook_makes_is_left_and_followed() {
    for rewritten in [false, true] {
        let clone = UserClone::new();
        let served = Served::start(&clone).await;
        clone.write("README.md", "improved\n");
        clone.sh_hook("post-commit", NOTES);
        if rewritten {
            clone.sh_hook(
                "pre-commit",
                "[ -e .git/noted ] && exit 0\necho made > made.txt\ngit add made.txt",
            );
            clone.sh_hook(
                "commit-msg",
                "[ -e .git/noted ] && exit 0\necho 'ABC-1 improve' > \"$1\"",
            );
        }

        let made = served.run(commit(&clone)).await.finished().commit.unwrap();

        let ours = if rewritten {
            "ABC-1 improve"
        } else {
            "Improve"
        };
        assert_eq!(subjects(&clone), format!("note\n{ours}\nbegin the widget"));
        assert_eq!(made.subject, ours);
        assert_eq!(made.sha, clone.git(&clone.main, &["rev-parse", "HEAD~1"]));
        assert_eq!(made.index_problem, None);
        assert_eq!(clone.status(), "", "the index holds both");
    }
}

/// A commit made before it could be stopped is told of as made, though a hook
/// had its message say something else.
#[tokio::test]
async fn a_commit_stopped_once_it_was_made_is_told_of_and_followed() {
    without_a_console();
    let clone = UserClone::new();
    let served = Served::start(&clone).await;
    clone.write("README.md", "improved\n");
    clone.sh_hook("commit-msg", "echo 'ABC-1 improve' > \"$1\"");
    clone.sh_hook("post-commit", "echo waiting\nwhile :; do sleep 0.05; done");
    let action = served.begin(commit(&clone)).await;
    let mut following = served.follow(action, None).await;
    following
        .until(|event| matches!(event, GitActionEventKind::HookOutput { .. }))
        .await;

    served.cancel(action).await;
    let ran = following.through().await;

    let made = ran.outcome.commit.expect("it was made");
    assert_eq!(made.sha, clone.head());
    assert_eq!(made.subject, "ABC-1 improve");
    assert_eq!(made.index_problem, None);
    assert_eq!(clone.status(), "");
}

/// A Server told to stop has the index follow a commit it has made, though
/// its stop runs past its deadline first.
#[tokio::test]
async fn a_stopping_server_has_the_index_follow_a_commit_it_made() {
    without_a_console();
    let clone = UserClone::new();
    let served = Served::with(
        &clone,
        Setup {
            hook_grace: Duration::from_millis(300),
            shutdown: Some((Duration::from_millis(50), Duration::from_secs(20))),
            ..Setup::default()
        },
    )
    .await;
    clone.write("README.md", "improved\n");
    clone.sh_hook(
        "post-commit",
        "trap '' INT TERM\necho waiting\nwhile :; do sleep 0.05; done",
    );
    let action = served.begin(commit(&clone)).await;
    let mut following = served.follow(action, None).await;
    following
        .until(|event| matches!(event, GitActionEventKind::HookOutput { .. }))
        .await;
    drop(following);
    assert_ne!(clone.status(), "", "the index has yet to follow");

    served.stop_late().await;

    assert_eq!(subjects(&clone), "Improve\nbegin the widget");
    assert_eq!(clone.status(), "");
}

/// More files than are read of a listing are followed all together where
/// nothing else was staged, and are otherwise told of, with nothing that was
/// staged aside let go.
#[tokio::test]
async fn a_commit_of_more_files_than_are_listed_is_followed_whole_or_told_of() {
    let clone = UserClone::new();
    let served = Served::with(
        &clone,
        Setup {
            // Cut within the third name, which then reads as `lib`.
            listing_bytes: Some("has/1.txt\0has/2.txt\0lib".len()),
            ..Setup::default()
        },
    )
    .await;
    let change = |text: &str| {
        for file in ["has/1.txt", "has/2.txt", "lib.txt", "src/4.txt"] {
            clone.write(file, text);
        }
    };
    let only = |files: Value| {
        let mut asked = commit(&clone);
        asked["file_paths"] = files;
        asked
    };
    change("one\n");
    let made = served.run(commit(&clone)).await.finished().commit.unwrap();
    assert_eq!(made.index_problem, None);
    assert_eq!(clone.committed().len(), 4);
    assert_eq!(clone.status(), "");

    change("two\n");
    let all = json!(["has", "lib.txt", "src"]);
    let made = served
        .run(only(all.clone()))
        .await
        .finished()
        .commit
        .unwrap();
    assert_eq!(made.index_problem, None);
    assert_eq!(clone.status(), "");

    change("three\n");
    clone.write("lib/aside.txt", "aside\n");
    clone.git(&clone.main, &["add", "lib/aside.txt"]);
    let made = served.run(only(all)).await.finished().commit.unwrap();
    let problem = made.index_problem.expect("it says so");
    assert!(problem.contains("run `git reset` in "), "{problem}");
    assert_eq!(clone.git(&clone.main, &["show", ":lib/aside.txt"]), "aside");
}

/// A first commit lets go of nothing staged beside it either, however many
/// files are listed.
#[tokio::test]
async fn a_first_commit_leaves_what_else_is_staged() {
    for listing_bytes in [None, Some("has/1.txt\0ha".len())] {
        let clone = UserClone::new();
        let served = Served::with(
            &clone,
            Setup {
                listing_bytes,
                ..Setup::default()
            },
        )
        .await;
        // On a branch with no commit yet, all that was checked out is staged.
        clone.git(&clone.main, &["symbolic-ref", "HEAD", "refs/heads/fresh"]);
        for file in ["has/1.txt", "has/2.txt", "has/3.txt"] {
            clone.write(file, "new\n");
        }
        let mut asked = commit(&clone);
        asked["file_paths"] = json!(["has"]);

        let made = served.run(asked).await.finished().commit.unwrap();

        assert_eq!(subjects(&clone), "Improve");
        assert_eq!(clone.committed().len(), 3);
        assert_eq!(
            clone.git(&clone.main, &["show", ":README.md"]),
            "widget",
            "it is staged still"
        );
        match listing_bytes {
            None => {
                assert_eq!(made.index_problem, None);
                assert_eq!(clone.status(), "A  README.md");
            }
            Some(_) => {
                let problem = made.index_problem.expect("it says so");
                assert!(problem.contains("unstages all that is staged"), "{problem}");
            }
        }
    }
}

/// A hook asked to end puts away what it has begun, and is given time to.
#[tokio::test]
async fn a_hook_is_asked_to_end_before_it_is_ended() {
    without_a_console();
    let clone = UserClone::new();
    let served = Served::with(
        &clone,
        Setup {
            hook_grace: Duration::from_secs(10),
            ..Setup::default()
        },
    )
    .await;
    clone.write("README.md", "improved\n");
    clone.sh_hook(
        "pre-commit",
        "trap 'echo put away; rm half-done; exit 1' INT TERM\necho x > half-done\n\
         echo waiting\nwhile :; do sleep 0.05; done",
    );
    let action = served.begin(commit(&clone)).await;
    let mut following = served.follow(action, None).await;
    following
        .until(|event| matches!(event, GitActionEventKind::HookOutput { .. }))
        .await;
    assert!(clone.main.join("half-done").exists());

    served.cancel(action).await;
    let ran = following.through().await;

    assert_eq!(ran.error().kind, GitActionErrorKind::Cancelled);
    assert!(
        !clone.main.join("half-done").exists(),
        "it put away what it had begun"
    );
    assert_eq!(
        ran.output().last().map(String::as_str),
        Some("put away"),
        "and is heard as it does"
    );
    assert_eq!(ran.outcome.commit, None);
    assert_eq!(ran.error().message, "the commit was cancelled");
}

/// One that will not end is ended once its time is up, and a lock file left in
/// other Gits' way is told of, and left to whoever can tell whose it is.
#[tokio::test]
async fn a_hook_that_will_not_end_is_ended_and_the_lock_it_left_is_told_of() {
    without_a_console();
    let clone = UserClone::new();
    let served = Served::with(
        &clone,
        Setup {
            hook_grace: Duration::from_millis(200),
            ..Setup::default()
        },
    )
    .await;
    clone.write("README.md", "improved\n");
    let beat = clone.root.join("beat");
    clone.sh_hook(
        "pre-commit",
        &format!(
            "trap '' INT TERM\ntouch .git/index.lock\necho waiting\n\
             while :; do echo x >> '{}'; sleep 0.05; done",
            spelled(&beat)
        ),
    );
    let action = served.begin(commit(&clone)).await;
    let mut following = served.follow(action, None).await;
    following
        .until(|event| matches!(event, GitActionEventKind::HookOutput { .. }))
        .await;
    served.cancel(action).await;
    let ran = following.through().await;

    assert_eq!(ran.error().kind, GitActionErrorKind::Cancelled);
    assert!(
        ran.error().message.contains("index.lock")
            && ran.error().message.contains("delete it once no other Git"),
        "{}",
        ran.error().message
    );
    assert!(clone.main.join(".git/index.lock").exists());
    let length = || std::fs::metadata(&beat).unwrap().len();
    let at = length();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(length(), at, "the hook runs no more");
}

#[tokio::test]
async fn no_credential_and_nothing_of_a_secret_file_reaches_the_provider() {
    let clone = UserClone::new();
    let mut served = Served::start(&clone).await;
    clone.write(
        "config.txt",
        "github = ghp_0123456789abcdefghijABCDEF\nname = widget\n",
    );
    clone.write("deploy/.env.production", "GREETING=only-in-env\n");
    clone.write("certs/Server.PEM", "only-in-pem\n");
    clone.write("id_ed25519", "only-in-id\n");
    clone.write("token.KEY", "only-in-key\n");
    clone.write(
        "notes.md",
        "-----BEGIN RSA PRIVATE KEY-----\nMIIEowIBAAKCAQEA\n-----END RSA PRIVATE KEY-----\nbye\n",
    );
    let (_, prompt, _) = written!(
        served.codex, GIT_GENERATE_COMMIT_MESSAGE_PATH,
        json!({ "directory": clone.main }),
        json!({ "subject": "Improve", "body": "" })
        => GeneratedCommitMessage
    );
    for kept in [
        "ghp_0123",
        "only-in-env",
        "only-in-pem",
        "only-in-id",
        "only-in-key",
        "MIIEowIBAAKCAQEA",
    ] {
        assert!(!prompt.contains(kept), "{kept} was sent: {prompt}");
    }
    for told in [
        "name = widget",
        "bye",
        ".env.production",
        "Server.PEM",
        "id_ed25519",
        "token.KEY",
    ] {
        assert!(prompt.contains(told), "{told} was not: {prompt}");
    }

    // Nor from what is committed already.
    clone.git(&clone.main, &["switch", "--quiet", "-c", "feature/x"]);
    clone.git(&clone.main, &["add", "--all"]);
    clone.git(
        &clone.main,
        &["commit", "--quiet", "-m", "use ghp_zyxwvutsrqponmlkji0123"],
    );
    let (_, prompt, _) = written!(
        served.codex, GIT_GENERATE_PR_DRAFT_PATH,
        json!({ "directory": clone.main }),
        json!({ "title": "Improve", "body": "" })
        => GeneratedPullRequestDraft
    );
    for kept in ["ghp_", "only-in-env", "MIIEowIBAAKCAQEA"] {
        assert!(!prompt.contains(kept), "{kept} was sent: {prompt}");
    }
    assert!(prompt.contains("name = widget"));
}

#[tokio::test]
async fn a_file_called_much_as_a_secret_one_is_reaches_the_provider_cleaned() {
    let clone = UserClone::new();
    let mut served = Served::start(&clone).await;
    for (kept, name) in [
        ("env", ".env"),
        ("env-local", ".env.local"),
        ("rsa", "keys/ID_RSA"),
        ("rsa-bak", "id_rsa.bak"),
        ("ecdsa-sk", "id_ecdsa_sk"),
        ("ed25519-old", "id_ed25519_old"),
        ("xmss", "id_xmss"),
    ] {
        clone.write(
            name,
            &format!(
                "kept-{kept}
"
            ),
        );
    }
    for (told, name) in [
        ("map", "src/id_map.rs"),
        ("rsapi", "src/id_rsapi.rs"),
        ("public", "id_ed25519.pub"),
        ("old-public", "id_rsa_old.pub"),
        ("example", "app/.env.example"),
        ("sample", ".env.sample"),
        ("template", ".env.template"),
    ] {
        clone.write(
            name,
            &format!(
                "told-{told}
"
            ),
        );
    }
    clone.write(
        ".env.example",
        "told-root
TOKEN=ghp_0123456789abcdefghijABCDEF
",
    );
    let (_, prompt, _) = written!(
        served.codex, GIT_GENERATE_COMMIT_MESSAGE_PATH,
        json!({ "directory": clone.main }),
        json!({ "subject": "Improve", "body": "" })
        => GeneratedCommitMessage
    );
    assert!(!prompt.contains("kept-"), "{prompt}");
    assert!(!prompt.contains("ghp_0123"), "{prompt}");
    for told in [
        "map",
        "rsapi",
        "public",
        "old-public",
        "example",
        "sample",
        "template",
        "root",
    ] {
        let told = format!(
            "+told-{told}
"
        );
        assert_eq!(prompt.matches(&told).count(), 1, "{told}: {prompt}");
    }
}

/// A secret file called something else since is one still, whether its
/// renaming is yet to be committed, or was as the branch went on.
#[tokio::test]
async fn a_secret_file_renamed_is_kept_back_under_its_new_name() {
    let clone = UserClone::new();
    let mut served = Served::start(&clone).await;
    let secret = "kept-one\nkept-two\nkept-three\nkept-four\n";
    clone.commit("plain.txt", "told-one\ntold-two\n");
    clone.write(".env", secret);
    clone.git(&clone.main, &["add", "--force", ".env"]);
    clone.git(&clone.main, &["commit", "--quiet", "-m", "settings"]);
    clone.git(&clone.main, &["mv", ".env", "settings [1].txt"]);
    clone.git(&clone.main, &["mv", "plain.txt", "moved.txt"]);
    clone.write("moved.txt", "told-one\ntold-two\ntold-three\n");
    let (_, prompt, _) = written!(
        served.codex, GIT_GENERATE_COMMIT_MESSAGE_PATH,
        json!({ "directory": clone.main }),
        json!({ "subject": "Improve", "body": "" })
        => GeneratedCommitMessage
    );
    assert!(!prompt.contains("kept-"), "{prompt}");
    assert!(
        prompt.contains("settings [1].txt") && prompt.contains("+told-three"),
        "{prompt}"
    );

    // Made, and renamed twice, all since the base: only its last name is in
    // what the branch changes.
    clone.git(&clone.main, &["reset", "--quiet", "--hard", "origin/main"]);
    clone.git(&clone.main, &["switch", "--quiet", "-c", "feature/x"]);
    clone.commit("id_rsa", secret);
    for (from, to) in [("id_rsa", "once.txt"), ("once.txt", "twice.txt")] {
        clone.git(&clone.main, &["mv", from, to]);
        clone.git(&clone.main, &["commit", "--quiet", "-m", "rename"]);
    }
    clone.commit("told.txt", "told-of-the-branch");
    let (_, prompt, _) = written!(
        served.codex, GIT_GENERATE_PR_DRAFT_PATH,
        json!({ "directory": clone.main }),
        json!({ "title": "Improve", "body": "" })
        => GeneratedPullRequestDraft
    );
    assert!(prompt.contains("twice.txt"), "{prompt}");
    assert!(prompt.contains("+told-of-the-branch"), "{prompt}");
    // The message of the commit that made it says it, as no file of it does.
    assert!(!prompt.contains("+kept-"), "{prompt}");
}

#[tokio::test]
async fn reading_a_change_writes_nothing_to_the_repository() {
    let clone = UserClone::new();
    let mut served = Served::start(&clone).await;
    let before = partly_staged(&clone);
    clone.write("huge.txt", &"x\n".repeat(600 * 1024));
    clone.write("dir with space/é.txt", "read\n");
    let objects = || clone.git(&clone.main, &["count-objects", "-v"]);
    let held = objects();
    let (message, prompt, _) = written!(
        served.codex, GIT_GENERATE_COMMIT_MESSAGE_PATH,
        json!({ "directory": clone.main }),
        Value::Null
        => GeneratedCommitMessage
    );
    assert!(
        prompt.contains("+and not") && prompt.contains("+read"),
        "{prompt}"
    );
    assert!(prompt.contains("huge.txt | too large to read"), "{prompt}");
    assert!(prompt.len() < 100 * 1024);
    assert_eq!(message.subject, "Update 4 files", "each is counted");
    assert_eq!(objects(), held, "no object was written");
    assert_eq!(staged(&clone), before);

    let (message, prompt, _) = written!(
        served.codex, GIT_GENERATE_COMMIT_MESSAGE_PATH,
        json!({ "directory": clone.main, "file_paths": ["dir with space", "huge.txt"] }),
        Value::Null
        => GeneratedCommitMessage
    );
    assert_eq!(message.subject, "Add 2 files");
    assert!(!prompt.contains("and not"), "{prompt}");
    assert_eq!(objects(), held);
}

#[tokio::test]
async fn a_base_branch_is_a_branch_s_name_or_nothing() {
    let clone = UserClone::new();
    let served = Served::start(&clone).await;
    clone.write("README.md", "improved\n");
    let config = || std::fs::read_to_string(clone.main.join(".git/config")).unwrap();
    let before = config();
    for base in ["--global", "-x", "a b", "a..b", "x\ny", "main\n[alias]"] {
        for request in [
            json!({
                "directory": clone.main, "action": "commit", "feature_branch": true,
                "commit_message": "Improve", "base_branch": base,
            }),
            json!({
                "directory": clone.main, "action": "commit_push_pr", "feature_branch": true,
                "commit_message": "Improve", "base_branch": base,
            }),
        ] {
            let (_, refused) = served.refusal(GIT_STACKED_ACTIONS_PATH, request).await;
            assert_eq!(refused.kind, GitActionErrorKind::InvalidRequest, "{base:?}");
        }
        let (_, refused) = served
            .refusal(
                GIT_GENERATE_PR_DRAFT_PATH,
                json!({ "directory": clone.main, "base_branch": base }),
            )
            .await;
        assert_eq!(refused.kind, GitActionErrorKind::InvalidRequest, "{base:?}");
    }
    assert_eq!(config(), before);
    assert_eq!(clone.branch(), "main");
}

#[tokio::test]
async fn a_pull_request_that_was_open_already_is_not_linked_as_one_the_session_created() {
    let clone = UserClone::new();
    let mut served = Served::start(&clone).await;
    clone.git(&clone.main, &["switch", "--quiet", "-c", "feature/fix"]);
    clone.commit("fix.txt", "fix it");
    clone.git(
        &clone.main,
        &["push", "--quiet", "--set-upstream", "origin", "feature/fix"],
    );
    let session = served.idle_session(&clone.main, "Fix it").await;
    *reads_open(&served.github).lock().unwrap() = Some(open_on(5, "feature/fix"));
    let pr = served
        .run(json!({
            "directory": clone.main, "action": "create_pr", "session_id": session,
        }))
        .await
        .finished()
        .pr
        .unwrap();
    assert!(pr.already_open && pr.linked);
    let links = served
        .session_where(session, |session| !session.linked_pull_requests.is_empty())
        .await
        .linked_pull_requests;
    assert_eq!(links.len(), 1);
    assert_eq!(links[0].source, PullRequestLinkSource::Manual);
}

#[tokio::test]
async fn a_draft_is_written_of_what_is_yet_to_be_committed_where_nothing_is() {
    let clone = UserClone::new();
    let mut served = Served::start(&clone).await;
    let (_, refused) = served
        .refusal(
            GIT_GENERATE_PR_DRAFT_PATH,
            json!({ "directory": clone.main }),
        )
        .await;
    assert_eq!(refused.kind, GitActionErrorKind::InvalidRequest);
    assert_eq!(refused.message, "the branch has nothing that main does not");

    clone.write("README.md", "improved\n");
    clone.write("spin.txt", "spins\n");
    let request = json!({ "directory": clone.main });
    let (draft, prompt, _) = written!(
        served.codex, GIT_GENERATE_PR_DRAFT_PATH, request.clone(),
        json!({ "title": "Spin the widget", "body": "It spins." })
        => GeneratedPullRequestDraft
    );
    assert_eq!(draft.title, "Spin the widget");
    assert_eq!(draft.base_branch, "main");
    for told in ["+spins", "+improved", "still to be committed"] {
        assert!(prompt.contains(told), "{told} is not in: {prompt}");
    }
    assert!(!prompt.contains("main into main"), "{prompt}");
    let (draft, _, _) = written!(
        served.codex, GIT_GENERATE_PR_DRAFT_PATH, request, Value::Null
        => GeneratedPullRequestDraft
    );
    assert_eq!(draft.title, "Update 2 files");
    assert_eq!(draft.body, "- README.md\n- spin.txt");

    // What is committed is what it is of, once anything is.
    clone.git(&clone.main, &["switch", "--quiet", "-c", "feature/x"]);
    clone.commit("README.md", "improve it");
    let (_, prompt, _) = written!(
        served.codex, GIT_GENERATE_PR_DRAFT_PATH,
        json!({ "directory": clone.main }), Value::Null
        => GeneratedPullRequestDraft
    );
    assert!(!prompt.contains("+spins"), "{prompt}");
}

/// Outside a Session, with a Landing whose own Provider cannot be used, the
/// first that is turned on and can writes it.
#[tokio::test]
async fn the_first_provider_that_can_writes_where_the_landing_s_cannot() {
    let clone = UserClone::new();
    let mut served = Served::with(
        &clone,
        Setup {
            codex: Some(ProviderUnavailability::NotSignedIn),
            ..Setup::default()
        },
    )
    .await;
    clone.write("README.md", "improved\n");
    let (message, _, at) = written!(
        served.claude, GIT_GENERATE_COMMIT_MESSAGE_PATH,
        json!({ "directory": clone.main }),
        json!({ "subject": "Improve", "body": "" })
        => GeneratedCommitMessage
    );
    assert!(message.provenance.generated_by_errand);
    assert_eq!(at, selection("claude", "cheap"));
    assert!(served.codex.try_next_errand().is_none());
}

#[tokio::test]
async fn a_replay_is_held_to_its_bytes_though_its_lines_are_few() {
    let clone = UserClone::new();
    let served = Served::start(&clone).await;
    clone.write("README.md", "improved\n");
    let lines = (0..100)
        .map(|number| format!("out {number:03}{}", "x".repeat(3_997)))
        .collect::<Vec<_>>();
    clone.hooks.steps(
        "pre-commit",
        &lines.iter().map(String::as_str).collect::<Vec<_>>(),
    );
    let action = served.begin(commit(&clone)).await;
    served.follow(action, None).await.through().await.finished();
    let replayed = served.follow(action, None).await.through().await.output();
    assert_eq!(replayed.len(), 256 * 1024 / 4_000);
    assert!(replayed.last().unwrap().starts_with("099"));
}
