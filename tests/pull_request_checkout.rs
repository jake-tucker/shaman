//! A pull request checked out by real Git, and a Worktree's status read by
//! it, against temporary bare `upstream`, `origin` and `fork` repositories
//! that GitHub's own URLs reach through `url.<base>.insteadOf`, as GitHub
//! keeps a pull request's head at `refs/pull/<n>/head` of its base
//! repository.

use std::{
    path::{Path, PathBuf},
    process::Command,
};

use shaman::{
    protocol::WorkingTreeFile,
    source_control::{
        GitSourceControl, PullRequestCheckedOut, PullRequestCheckoutPlace, PullRequestCheckoutPlan,
        PullRequestCheckoutRefusal, PullRequestPush, SourceControl, WorkingIn,
    },
};

const UPSTREAM_URL: &str = "https://github.com/acme/widget.git";
const ORIGIN_URL: &str = "https://github.com/me/widget.git";
const FORK_URL: &str = "https://github.com/forker/widget.git";

/// A path as a Git URL or configuration value spells it, on every platform.
fn spelled(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

/// The repositories a test checks pull requests out of, and the Git
/// configuration reaching them by GitHub's URLs.
struct Fixture {
    _temporary: tempfile::TempDir,
    config: PathBuf,
    upstream: PathBuf,
    fork: PathBuf,
    seed: PathBuf,
    main: PathBuf,
    adapter: GitSourceControl,
}

impl Fixture {
    fn git(&self, directory: &Path, args: &[&str]) -> String {
        git_with(&self.config, directory, args)
    }

    fn commit(&self, directory: &Path, file: &str, contents: &str) -> String {
        std::fs::write(directory.join(file), contents).unwrap();
        self.git(directory, &["add", file]);
        self.git(
            directory,
            &["commit", "--quiet", "-m", &format!("write {file}")],
        );
        self.git(directory, &["rev-parse", "HEAD"])
    }

    /// Publishes the seed's `branch` as pull request `number`'s head in the
    /// base repository, and as `branch` in `repository`.
    fn publish(&self, number: u64, branch: &str, repository: &Path) -> String {
        let head = self.git(&self.seed, &["rev-parse", branch]);
        self.git(
            &self.seed,
            &[
                "push",
                "--quiet",
                "--force",
                &spelled(repository),
                &format!("{branch}:refs/heads/{branch}"),
            ],
        );
        self.git(
            &self.seed,
            &[
                "push",
                "--quiet",
                "--force",
                &spelled(&self.upstream),
                &format!("{branch}:refs/pull/{number}/head"),
            ],
        );
        head
    }

    fn plan(
        &self,
        number: u64,
        head_branch: &str,
        same_repository: bool,
        push: PullRequestPush,
        place: PullRequestCheckoutPlace,
    ) -> PullRequestCheckoutPlan {
        PullRequestCheckoutPlan {
            number,
            base_remote: "upstream".to_owned(),
            base_branch: "main".to_owned(),
            head_branch: head_branch.to_owned(),
            same_repository,
            push,
            place,
        }
    }

    async fn repository(&self) -> shaman::protocol::Repository {
        *self
            .adapter
            .discover(&self.main)
            .await
            .workspace
            .repository
            .expect("the clone is a Repository")
    }

    /// Fetches what `plan` is of and checks it out, no Session working
    /// anywhere.
    async fn check_out(
        &self,
        plan: &PullRequestCheckoutPlan,
    ) -> Result<PullRequestCheckedOut, PullRequestCheckoutRefusal> {
        self.check_out_beside(plan, &|_| false).await
    }

    async fn check_out_beside(
        &self,
        plan: &PullRequestCheckoutPlan,
        working_in: &WorkingIn<'_>,
    ) -> Result<PullRequestCheckedOut, PullRequestCheckoutRefusal> {
        let repository = self.repository().await;
        let fetched = self.adapter.fetch_pull_request(&self.main, plan).await?;
        self.adapter
            .checkout_pull_request(&repository, &self.main, plan, &fetched, working_in)
            .await
    }

    /// Pull request 7, `fix`, of the base repository itself, published one
    /// commit past `main`, and the commit it stands at.
    fn fix_published(&self) -> String {
        self.git(&self.seed, &["switch", "--quiet", "-c", "fix"]);
        self.commit(&self.seed, "fix.txt", "fixed\n");
        self.publish(7, "fix", &self.upstream)
    }

    /// Pull request 7 checked out in `place`.
    fn fix(&self, place: PullRequestCheckoutPlace) -> PullRequestCheckoutPlan {
        let push = PullRequestPush::Remote {
            remote: "upstream".into(),
        };
        self.plan(7, "fix", true, push, place)
    }

    fn fix_in_worktree(&self) -> PullRequestCheckoutPlan {
        self.fix(PullRequestCheckoutPlace::Worktree {
            fragment: "pr-7-fix".into(),
        })
    }

    fn fix_locally(&self) -> PullRequestCheckoutPlan {
        self.fix(PullRequestCheckoutPlace::Local {
            root: self.main.clone(),
        })
    }

    /// Every branch, Worktree and setting of the user's clone, which a
    /// checkout that fails leaves as it found them.
    fn held(&self) -> [String; 4] {
        [
            self.git(&self.main, &["for-each-ref", "refs/heads"]),
            self.git(&self.main, &["worktree", "list", "--porcelain"]),
            self.git(&self.main, &["symbolic-ref", "HEAD"]),
            std::fs::read_to_string(self.main.join(".git").join("config")).unwrap(),
        ]
    }

    fn config_of(&self, key: &str) -> Option<String> {
        let output = Command::new("git")
            .arg("-C")
            .arg(&self.main)
            .args(["config", "--local", "--get", key])
            .env("GIT_CONFIG_GLOBAL", &self.config)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .unwrap();
        output
            .status
            .success()
            .then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned())
    }
}

fn git_with(config: &Path, directory: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .arg("-C")
        .arg(directory)
        .args(args)
        .env("GIT_CONFIG_GLOBAL", config)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

/// `upstream` (acme/widget) with `main`; `origin` (me/widget) and `fork`
/// (forker/widget) cloned from it; and `main`, the user's clone of `origin`
/// with `upstream` beside it, on `main`.
fn fixture() -> Fixture {
    let temporary = tempfile::tempdir().unwrap();
    let root = shaman::paths::canonical(temporary.path()).unwrap();
    let config = root.join("gitconfig");
    let upstream = root.join("upstream.git");
    let origin = root.join("origin.git");
    let fork = root.join("fork.git");
    let seed = root.join("seed");
    let main = root.join("main");
    crate::support::git_fixture::materialize_cached("pull-request-checkout-v1", &root, |staging| {
        let staging_root = crate::support::git_fixture::canonical_dir(staging);
        let staging_config = staging_root.join("gitconfig");
        let staging_upstream = staging_root.join("upstream.git");
        let staging_origin = staging_root.join("origin.git");
        let staging_fork = staging_root.join("fork.git");
        let staging_seed = staging_root.join("seed");
        let staging_main = staging_root.join("main");
        let cfg_body = format!(
            "[user]\n\tname = Shaman Test\n\temail = shaman@example.invalid\n\
             [commit]\n\tgpgsign = false\n\
             [init]\n\tdefaultBranch = main\n\
             [protocol \"file\"]\n\tallow = always\n\
             [core]\n\tautocrlf = false\n\
             [url \"{}\"]\n\tinsteadOf = {UPSTREAM_URL}\n\
             [url \"{}\"]\n\tinsteadOf = {ORIGIN_URL}\n\
             [url \"{}\"]\n\tinsteadOf = {FORK_URL}\n",
            spelled(&staging_upstream),
            spelled(&staging_origin),
            spelled(&staging_fork),
        );
        std::fs::write(&staging_config, cfg_body).unwrap();
        git_with(
            &staging_config,
            &staging_root,
            &["init", "--quiet", "-b", "main", &spelled(&staging_seed)],
        );
        std::fs::write(staging_seed.join("README.md"), "widget\n").unwrap();
        git_with(&staging_config, &staging_seed, &["add", "README.md"]);
        git_with(
            &staging_config,
            &staging_seed,
            &["commit", "--quiet", "-m", "begin"],
        );
        git_with(
            &staging_config,
            &staging_root,
            &[
                "init",
                "--quiet",
                "--bare",
                "-b",
                "main",
                &spelled(&staging_upstream),
            ],
        );
        git_with(
            &staging_config,
            &staging_seed,
            &[
                "push",
                "--quiet",
                &spelled(&staging_upstream),
                "main:refs/heads/main",
            ],
        );
        crate::support::git_fixture::copy_dir_recursive(&staging_upstream, &staging_origin);
        crate::support::git_fixture::copy_dir_recursive(&staging_upstream, &staging_fork);
        git_with(
            &staging_config,
            &staging_root,
            &["clone", "--quiet", ORIGIN_URL, &spelled(&staging_main)],
        );
        git_with(
            &staging_config,
            &staging_main,
            &["remote", "add", "upstream", UPSTREAM_URL],
        );
        git_with(
            &staging_config,
            &staging_main,
            &["fetch", "--quiet", "upstream"],
        );
        let _ = std::fs::remove_file(&staging_config);
    });
    // Git for Windows converts line endings by its system configuration, which
    // the Server's Git reads and the fixture's does not, so each would take the
    // other's checkout for modified.
    let cfg_body = format!(
        "[user]\n\tname = Shaman Test\n\temail = shaman@example.invalid\n\
         [commit]\n\tgpgsign = false\n\
         [init]\n\tdefaultBranch = main\n\
         [protocol \"file\"]\n\tallow = always\n\
         [core]\n\tautocrlf = false\n\
         [url \"{}\"]\n\tinsteadOf = {UPSTREAM_URL}\n\
         [url \"{}\"]\n\tinsteadOf = {ORIGIN_URL}\n\
         [url \"{}\"]\n\tinsteadOf = {FORK_URL}\n",
        spelled(&upstream),
        spelled(&origin),
        spelled(&fork),
    );
    std::fs::write(&config, cfg_body).unwrap();
    let adapter = GitSourceControl::default().with_configuration_file(&config);
    Fixture {
        _temporary: temporary,
        config,
        upstream,
        fork,
        seed,
        main,
        adapter,
    }
}

fn files(files: &[WorkingTreeFile]) -> Vec<String> {
    files
        .iter()
        .map(|file| format!("{:?} {}", file.change, file.path))
        .collect()
}

#[tokio::test]
async fn a_worktree_s_status_is_read_against_its_upstream_and_default_branch() {
    let fixture = fixture();
    let main = &fixture.main;
    let status = fixture.adapter.working_tree_status(main).await.unwrap();
    assert_eq!(status.branch.as_deref(), Some("main"));
    assert!(status.is_default_branch);
    // `upstream` is asked of first, though only `origin` has a HEAD.
    assert_eq!(status.default_base_branch.as_deref(), Some("upstream/main"));
    assert_eq!(status.ahead_of_default_count, 0);

    fixture.git(main, &["switch", "--quiet", "-c", "feature"]);
    fixture.commit(main, "one.txt", "1");
    fixture.commit(main, "two.txt", "2");
    fixture.git(main, &["push", "--quiet", "-u", "origin", "feature"]);
    fixture.commit(main, "three.txt", "3");
    std::fs::write(main.join("README.md"), "changed\n").unwrap();
    std::fs::write(main.join("staged.txt"), "staged\n").unwrap();
    fixture.git(main, &["add", "staged.txt"]);
    std::fs::write(main.join("loose.txt"), "loose\n").unwrap();

    let status = fixture.adapter.working_tree_status(main).await.unwrap();
    assert_eq!(status.branch.as_deref(), Some("feature"));
    assert!(!status.is_default_branch);
    assert_eq!(status.upstream_ref.as_deref(), Some("origin/feature"));
    assert_eq!((status.ahead_count, status.behind_count), (1, 0));
    assert_eq!(status.ahead_of_default_count, 3);
    assert_eq!(files(&status.staged), ["Added staged.txt"]);
    assert_eq!(files(&status.unstaged), ["Modified README.md"]);
    assert_eq!(status.untracked, ["loose.txt"]);
    assert_eq!(
        status.head_sha,
        Some(fixture.git(main, &["rev-parse", "HEAD"]))
    );

    let remotes = fixture.adapter.remotes(main).await.unwrap();
    let named = remotes
        .iter()
        .map(|remote| (remote.name.as_str(), remote.url.as_str()))
        .collect::<Vec<_>>();
    // Read as configured, before Git rewrites them to where they reach.
    assert!(named.contains(&("origin", ORIGIN_URL)), "{named:?}");
    assert!(named.contains(&("upstream", UPSTREAM_URL)), "{named:?}");
}

#[tokio::test]
async fn a_local_checkout_refuses_tracked_changes_and_keeps_untracked_files_out_of_its_way() {
    let fixture = fixture();
    let main = &fixture.main;
    fixture.git(&fixture.seed, &["switch", "--quiet", "-c", "fix"]);
    fixture.commit(&fixture.seed, "fix.txt", "fixed\n");
    let head = fixture.publish(7, "fix", &fixture.upstream);
    let plan = fixture.plan(
        7,
        "fix",
        true,
        PullRequestPush::Remote {
            remote: "upstream".into(),
        },
        PullRequestCheckoutPlace::Local { root: main.clone() },
    );

    std::fs::write(main.join("README.md"), "mine\n").unwrap();
    assert_eq!(
        fixture.check_out(&plan).await,
        Err(PullRequestCheckoutRefusal::TrackedChanges)
    );
    fixture.git(main, &["checkout", "--", "README.md"]);

    // An untracked file the pull request has: it stays, and Git refuses.
    std::fs::write(main.join("fix.txt"), "mine\n").unwrap();
    assert!(matches!(
        fixture.check_out(&plan).await,
        Err(PullRequestCheckoutRefusal::UntrackedCollision(_))
    ));
    assert_eq!(
        std::fs::read_to_string(main.join("fix.txt")).unwrap(),
        "mine\n"
    );
    std::fs::remove_file(main.join("fix.txt")).unwrap();
    // The branch the refused attempt made is left where it began.
    let _ = Command::new("git")
        .arg("-C")
        .arg(main)
        .args(["branch", "-D", "fix"])
        .env("GIT_CONFIG_GLOBAL", &fixture.config)
        .output();

    // One it does not have is left where it stands.
    std::fs::write(main.join("notes.txt"), "mine\n").unwrap();
    let checked = fixture.check_out(&plan).await.unwrap();
    assert_eq!(checked.branch, "fix");
    assert!(checked.is_on_pr_head);
    assert_eq!(fixture.git(main, &["rev-parse", "HEAD"]), head);
    assert_eq!(
        fixture.git(main, &["symbolic-ref", "--short", "HEAD"]),
        "fix"
    );
    assert_eq!(
        std::fs::read_to_string(main.join("notes.txt")).unwrap(),
        "mine\n"
    );
    assert_eq!(
        fixture.config_of("branch.fix.remote").as_deref(),
        Some("upstream")
    );
    assert_eq!(
        fixture.config_of("branch.fix.merge").as_deref(),
        Some("refs/heads/fix")
    );
    assert_eq!(
        fixture
            .config_of("branch.fix.shaman-pull-request")
            .as_deref(),
        Some("7")
    );
}

#[tokio::test]
async fn a_worktree_checkout_makes_one_reuses_it_and_never_loses_what_it_holds() {
    let fixture = fixture();
    let main = &fixture.main;
    fixture.git(&fixture.seed, &["switch", "--quiet", "-c", "fix"]);
    fixture.commit(&fixture.seed, "fix.txt", "fixed\n");
    let head = fixture.publish(7, "fix", &fixture.upstream);
    let worktree = || {
        fixture.plan(
            7,
            "fix",
            true,
            PullRequestPush::Remote {
                remote: "upstream".into(),
            },
            PullRequestCheckoutPlace::Worktree {
                fragment: "pr-7-fix-it".into(),
            },
        )
    };
    let made = fixture.check_out(&worktree()).await.unwrap();
    let root = shaman::paths::canonical(main.join(".worktrees").join("pr-7-fix-it")).unwrap();
    assert_eq!(made.root, root);
    assert!(!made.reused_worktree);
    assert!(made.is_on_pr_head);
    assert_eq!(fixture.git(&root, &["rev-parse", "HEAD"]), head);
    assert_eq!(
        fixture
            .config_of("branch.fix.shaman-base-branch")
            .as_deref(),
        Some("main")
    );
    let pointer = std::fs::read_to_string(root.join(".git")).unwrap();
    let registration = PathBuf::from(
        pointer
            .trim_end_matches(['\r', '\n'])
            .strip_prefix("gitdir: ")
            .unwrap(),
    );
    assert!(registration.join("shaman-managed").is_file());
    // The managed directory stays out of the main Worktree's status.
    let status = fixture.adapter.working_tree_status(main).await.unwrap();
    assert!(status.untracked.is_empty(), "{:?}", status.untracked);

    // The pull request moves on: the clean Worktree is moved forward.
    fixture.commit(&fixture.seed, "fix.txt", "fixed again\n");
    let moved = fixture.publish(7, "fix", &fixture.upstream);
    let reused = fixture.check_out(&worktree()).await.unwrap();
    assert!(reused.reused_worktree);
    assert!(reused.is_on_pr_head);
    assert_eq!(reused.root, root);
    assert_eq!(fixture.git(&root, &["rev-parse", "HEAD"]), moved);

    // Uncommitted changes keep it where it is.
    std::fs::write(root.join("README.md"), "mine\n").unwrap();
    fixture.commit(&fixture.seed, "fix.txt", "third\n");
    fixture.publish(7, "fix", &fixture.upstream);
    let dirty = fixture.check_out(&worktree()).await.unwrap();
    assert!(dirty.reused_worktree);
    assert!(!dirty.is_on_pr_head);
    assert_eq!(fixture.git(&root, &["rev-parse", "HEAD"]), moved);
    assert_eq!(
        std::fs::read_to_string(root.join("README.md")).unwrap(),
        "mine\n"
    );

    // So does a commit of its own the pull request does not have.
    fixture.git(&root, &["checkout", "--", "README.md"]);
    let local = fixture.commit(&root, "local.txt", "local\n");
    let committed = fixture.check_out(&worktree()).await.unwrap();
    assert!(!committed.is_on_pr_head);
    assert_eq!(fixture.git(&root, &["rev-parse", "HEAD"]), local);

    // A pull request whose branch the main Worktree has is checked out
    // there, locally, and never beside it.
    fixture.git(main, &["switch", "--quiet", "-c", "solo"]);
    fixture.git(&fixture.seed, &["switch", "--quiet", "-c", "solo", "main"]);
    fixture.publish(9, "solo", &fixture.upstream);
    let refused = fixture
        .check_out(&fixture.plan(
            9,
            "solo",
            true,
            PullRequestPush::Remote {
                remote: "upstream".into(),
            },
            PullRequestCheckoutPlace::Worktree {
                fragment: "pr-9-solo".into(),
            },
        ))
        .await;
    assert!(
        matches!(
            refused,
            Err(PullRequestCheckoutRefusal::CheckedOutInMain { .. })
        ),
        "{refused:?}"
    );
}

#[tokio::test]
async fn a_fork_s_pull_request_is_pushed_by_url_only_where_its_maintainers_may() {
    let fixture = fixture();
    let main = &fixture.main;
    // Its maintainers may push to it: `git push` reaches the fork's branch,
    // with no remote named for the fork.
    fixture.git(&fixture.seed, &["switch", "--quiet", "-c", "feature-x"]);
    fixture.commit(&fixture.seed, "x.txt", "x\n");
    let head = fixture.publish(8, "feature-x", &fixture.fork);
    let checked = fixture
        .check_out(&fixture.plan(
            8,
            "feature-x",
            false,
            PullRequestPush::Url {
                url: FORK_URL.into(),
            },
            PullRequestCheckoutPlace::Worktree {
                fragment: "pr-8-x".into(),
            },
        ))
        .await
        .unwrap();
    assert_eq!(checked.branch, "feature-x");
    assert_eq!(fixture.git(&checked.root, &["rev-parse", "HEAD"]), head);
    assert_eq!(
        fixture.config_of("branch.feature-x.pushRemote").as_deref(),
        Some(FORK_URL)
    );
    assert_eq!(
        fixture.config_of("branch.feature-x.remote").as_deref(),
        Some(FORK_URL)
    );
    let mut remotes = fixture
        .git(main, &["remote"])
        .lines()
        .map(str::to_owned)
        .collect::<Vec<_>>();
    remotes.sort();
    assert_eq!(remotes, ["origin", "upstream"]);
    let pushed = fixture.commit(&checked.root, "y.txt", "y\n");
    fixture.git(&checked.root, &["push", "--quiet"]);
    assert_eq!(
        fixture.git(&fixture.fork, &["rev-parse", "refs/heads/feature-x"]),
        pushed
    );

    // Its maintainers may not: read-only, on a branch of its own beside the
    // `main` the user has.
    fixture.git(&fixture.seed, &["switch", "--quiet", "main"]);
    fixture.commit(&fixture.seed, "fork.txt", "fork\n");
    let head = fixture.publish(10, "main", &fixture.fork);
    let read_only = fixture
        .check_out(&fixture.plan(
            10,
            "main",
            false,
            PullRequestPush::ReadOnly,
            PullRequestCheckoutPlace::Worktree {
                fragment: "pr-10-fork".into(),
            },
        ))
        .await
        .unwrap();
    assert_eq!(read_only.branch, "pr/10-main");
    assert!(read_only.is_on_pr_head);
    assert_eq!(fixture.git(&read_only.root, &["rev-parse", "HEAD"]), head);
    assert_eq!(fixture.config_of("branch.pr/10-main.pushRemote"), None);
    assert_eq!(fixture.config_of("branch.pr/10-main.remote"), None);
    assert_eq!(
        fixture
            .config_of("branch.pr/10-main.shaman-pull-request")
            .as_deref(),
        Some("10")
    );
    // The user's own `main` is where it was.
    assert_eq!(
        fixture.git(main, &["rev-parse", "main"]),
        fixture.git(main, &["rev-parse", "upstream/main"])
    );
}

#[tokio::test]
async fn a_pull_request_s_branch_is_never_read_as_an_option_of_git() {
    let fixture = fixture();
    fixture.publish(7, "main", &fixture.fork);
    for branch in ["-D", "--detach", "a..b", ""] {
        let refused = fixture
            .check_out(&fixture.plan(
                7,
                branch,
                false,
                PullRequestPush::ReadOnly,
                PullRequestCheckoutPlace::Worktree {
                    fragment: "pr-7-x".into(),
                },
            ))
            .await;
        assert!(
            matches!(refused, Err(PullRequestCheckoutRefusal::Failed(_))),
            "{branch:?}: {refused:?}"
        );
    }
    assert!(!fixture.main.join(".worktrees").exists());
}

#[tokio::test]
async fn a_branch_s_own_commits_and_changes_are_told_against_its_base() {
    let fixture = fixture();
    let main = &fixture.main;
    fixture.git(main, &["switch", "--quiet", "-c", "feature"]);
    fixture.commit(main, "one.txt", "1\n");
    let second = fixture.commit(main, "two.txt", "2\n");
    std::fs::write(main.join("README.md"), "changed\n").unwrap();
    let log = fixture
        .adapter
        .log_since(main, "upstream/main", 10)
        .await
        .unwrap();
    let subjects = log
        .iter()
        .map(|commit| commit.subject.as_str())
        .collect::<Vec<_>>();
    assert_eq!(subjects, ["write two.txt", "write one.txt"]);
    assert_eq!(log[0].sha, second);
    let diff = fixture
        .adapter
        .diff_against(main, "upstream/main", 64 * 1024)
        .await
        .unwrap();
    for name in ["one.txt", "two.txt", "README.md"] {
        assert!(diff.contains(name), "{name} in {diff}");
    }
    let cut = fixture
        .adapter
        .diff_against(main, "upstream/main", 40)
        .await
        .unwrap();
    assert_eq!(cut.len(), 40);
}

#[tokio::test]
async fn a_worktree_a_session_works_in_is_neither_switched_nor_moved() {
    let fixture = fixture();
    let head = fixture.fix_published();
    let made = fixture.check_out(&fixture.fix_in_worktree()).await.unwrap();
    fixture.commit(&fixture.seed, "fix.txt", "fixed again\n");
    let moved = fixture.publish(7, "fix", &fixture.upstream);
    let root = made.root.clone();
    let reused = fixture
        .check_out_beside(&fixture.fix_in_worktree(), &|asked: &Path| asked == root)
        .await
        .unwrap();
    assert!(reused.reused_worktree);
    assert!(!reused.is_on_pr_head);
    assert_eq!(fixture.git(&made.root, &["rev-parse", "HEAD"]), head);
    let before = fixture.held();
    let local = fixture.fix_locally();
    assert_eq!(
        fixture.check_out_beside(&local, &|_| true).await,
        Err(PullRequestCheckoutRefusal::Working)
    );
    assert_eq!(fixture.held(), before);
    // Idle, it is moved.
    let idle = fixture.check_out(&fixture.fix_in_worktree()).await.unwrap();
    assert!(idle.is_on_pr_head);
    assert_eq!(fixture.git(&made.root, &["rev-parse", "HEAD"]), moved);
}

/// Its author rewrote the pull request: a Worktree standing where it was
/// published follows it, and one holding a commit of its own does not.
#[tokio::test]
async fn a_rewritten_pull_request_is_followed_where_nothing_of_the_user_s_is_lost() {
    let fixture = fixture();
    let first = fixture.fix_published();
    let made = fixture.check_out(&fixture.fix_in_worktree()).await.unwrap();
    let at = || fixture.git(&made.root, &["rev-parse", "HEAD"]);
    let rewrite = |contents: &str| {
        std::fs::write(fixture.seed.join("fix.txt"), contents).unwrap();
        fixture.git(
            &fixture.seed,
            &["commit", "--quiet", "--all", "--amend", "-m", contents],
        );
        fixture.publish(7, "fix", &fixture.upstream)
    };
    let rewritten = rewrite("rewritten");
    assert_ne!(rewritten, first);
    let followed = fixture.check_out(&fixture.fix_in_worktree()).await.unwrap();
    assert!(followed.is_on_pr_head && followed.reused_worktree);
    assert_eq!(at(), rewritten);

    // Fetched while something stood changed there, and rewritten again
    // since: what it stands at was published all the same.
    std::fs::write(made.root.join("README.md"), "mine\n").unwrap();
    rewrite("again");
    let dirty = fixture.check_out(&fixture.fix_in_worktree()).await.unwrap();
    assert!(!dirty.is_on_pr_head);
    assert_eq!(at(), rewritten);
    fixture.git(&made.root, &["checkout", "--", "README.md"]);
    let third = rewrite("a third time");
    let followed = fixture.check_out(&fixture.fix_in_worktree()).await.unwrap();
    assert!(followed.is_on_pr_head);
    assert_eq!(at(), third);

    let own = fixture.commit(&made.root, "own.txt", "own\n");
    rewrite("a fourth");
    let kept = fixture.check_out(&fixture.fix_in_worktree()).await.unwrap();
    assert!(!kept.is_on_pr_head);
    assert_eq!(at(), own);
}

#[tokio::test]
async fn a_worktree_naming_its_registration_relative_to_itself_is_marked_shaman_s() {
    let fixture = fixture();
    fixture.fix_published();
    // Read by a Git new enough to, and passed over by any other.
    fixture.git(
        &fixture.main,
        &["config", "worktree.useRelativePaths", "true"],
    );
    let made = fixture.check_out(&fixture.fix_in_worktree()).await.unwrap();
    let registration = fixture.git(
        &made.root,
        &["rev-parse", "--path-format=absolute", "--git-dir"],
    );
    assert!(Path::new(&registration).join("shaman-managed").is_file());
}

/// What a switch says is read for what stands in its way, so Git is run to
/// say it in English whatever its user speaks. Which languages a machine has
/// Git speak differs, so it is asked through a hook of the user's, which Git
/// runs as it was run itself.
#[tokio::test]
async fn git_is_switched_in_english_whatever_its_user_speaks() {
    let mut fixture = fixture();
    fixture.fix_published();
    fixture.adapter = GitSourceControl::default()
        .with_configuration_file(&fixture.config)
        .with_environment("LC_ALL", "de_DE.UTF-8")
        .with_environment("LANGUAGE", "de");
    let hook = fixture
        .main
        .join(".git")
        .join("hooks")
        .join("post-checkout");
    std::fs::create_dir_all(hook.parent().unwrap()).unwrap();
    std::fs::write(
        &hook,
        "#!/bin/sh\nprintf '%s/%s' \"$LC_ALL\" \"$LANGUAGE\" > .git/spoken\n",
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    fixture.check_out(&fixture.fix_locally()).await.unwrap();
    let spoken = std::fs::read_to_string(fixture.main.join(".git").join("spoken")).unwrap();
    assert_eq!(spoken, "C/");
}

/// What fails once the branch and Worktree are made — here, recording on the
/// branch which pull request it is for — takes both with it, and puts back
/// the branch that was checked out.
#[tokio::test]
async fn a_checkout_that_fails_part_way_leaves_nothing_it_made() {
    let fixture = fixture();
    fixture.fix_published();
    let lock = fixture.main.join(".git").join("config.lock");
    let before = fixture.held();
    for plan in [fixture.fix_in_worktree(), fixture.fix_locally()] {
        std::fs::write(&lock, "").unwrap();
        let refused = fixture.check_out(&plan).await;
        assert!(
            matches!(refused, Err(PullRequestCheckoutRefusal::Failed(_))),
            "{refused:?}"
        );
        assert_eq!(fixture.held(), before);
        assert!(!fixture.main.join(".worktrees").join("pr-7-fix").exists());
        std::fs::remove_file(&lock).unwrap();
    }
    // Nothing in the way of the next.
    let made = fixture.check_out(&fixture.fix_in_worktree()).await.unwrap();
    assert!(made.root.ends_with("pr-7-fix"));
}

/// A branch found here is no checkout's to take away, however it fails.
#[tokio::test]
async fn a_checkout_that_fails_part_way_keeps_the_branch_it_found() {
    let fixture = fixture();
    let head = fixture.fix_published();
    fixture.git(&fixture.main, &["fetch", "--quiet", "upstream"]);
    fixture.git(&fixture.main, &["branch", "--no-track", "fix", &head]);
    let before = fixture.held();
    let lock = fixture.main.join(".git").join("config.lock");
    std::fs::write(&lock, "").unwrap();
    for plan in [fixture.fix_in_worktree(), fixture.fix_locally()] {
        assert!(fixture.check_out(&plan).await.is_err());
        assert_eq!(fixture.held(), before);
    }
}

#[tokio::test]
async fn a_branch_that_went_its_own_way_keeps_what_it_tracks() {
    let fixture = fixture();
    let main = &fixture.main;
    fixture.fix_published();
    fixture.git(main, &["switch", "--quiet", "-c", "fix"]);
    let own = fixture.commit(main, "own.txt", "own\n");
    fixture.git(main, &["push", "--quiet", "-u", "origin", "fix"]);
    fixture.git(main, &["switch", "--quiet", "main"]);
    let before = fixture.held();
    let checked = fixture.check_out(&fixture.fix_in_worktree()).await.unwrap();
    assert_eq!(checked.branch, "fix");
    assert!(!checked.is_on_pr_head);
    assert!(!checked.pushable, "it pushes to the user's own fork");
    assert_eq!(fixture.git(&checked.root, &["rev-parse", "HEAD"]), own);
    assert_eq!(fixture.held()[3], before[3], "its configuration is its own");
}

#[tokio::test]
async fn a_revision_or_remote_is_never_read_as_an_option_of_git() {
    let fixture = fixture();
    let main = &fixture.main;
    let written = fixture.seed.join("written");
    let option = format!("--output={}", spelled(&written));
    for base in [option.as_str(), "-1", "", "main..HEAD", "no-such"] {
        let log = fixture.adapter.log_since(main, base, 1).await;
        assert!(log.is_err(), "{base:?}");
        let diff = fixture.adapter.diff_against(main, base, 99).await;
        assert!(diff.is_err(), "{base:?}");
    }
    assert!(!written.exists());
    let mut plan = fixture.fix_in_worktree();
    plan.base_remote = "--upload-pack=touch written".into();
    assert!(matches!(
        fixture.adapter.fetch_pull_request(main, &plan).await,
        Err(PullRequestCheckoutRefusal::Failed(why)) if why.contains("is no remote")
    ));
}

/// Two checkouts of one pull request overlap: the one that fetched first is
/// checked out last, and leaves the branch where the other moved it.
#[tokio::test]
async fn a_checkout_that_fetched_earlier_never_moves_the_branch_back() {
    let fixture = fixture();
    fixture.fix_published();
    let plan = fixture.fix_in_worktree();
    let made = fixture.check_out(&plan).await.unwrap();
    let repository = fixture.repository().await;
    let fetch = || fixture.adapter.fetch_pull_request(&fixture.main, &plan);

    fixture.commit(&fixture.seed, "fix.txt", "second\n");
    fixture.publish(7, "fix", &fixture.upstream);
    let earlier = fetch().await.unwrap();
    fixture.commit(&fixture.seed, "fix.txt", "third\n");
    let latest = fixture.publish(7, "fix", &fixture.upstream);
    let later = fetch().await.unwrap();
    for fetched in [&later, &earlier] {
        let checked = fixture
            .adapter
            .checkout_pull_request(&repository, &fixture.main, &plan, fetched, &|_| false)
            .await
            .unwrap();
        assert!(checked.is_on_pr_head);
        assert_eq!(fixture.git(&made.root, &["rev-parse", "HEAD"]), latest);
    }
}

/// What the user had Git ignore is theirs all the same: a pull request that
/// brings a file of its name neither moves over it nor switches to itself.
#[tokio::test]
async fn an_ignored_file_in_the_way_is_never_written_over() {
    let fixture = fixture();
    fixture.fix_published();
    let exclude = fixture.main.join(".git").join("info").join("exclude");
    std::fs::create_dir_all(exclude.parent().unwrap()).unwrap();
    std::fs::write(&exclude, "*.log\n").unwrap();
    let made = fixture.check_out(&fixture.fix_in_worktree()).await.unwrap();
    let before = fixture.git(&made.root, &["rev-parse", "HEAD"]);
    fixture.commit(&fixture.seed, "run.log", "theirs\n");
    fixture.publish(7, "fix", &fixture.upstream);
    let mine = made.root.join("run.log");
    std::fs::write(&mine, "mine\n").unwrap();
    let kept = fixture.check_out(&fixture.fix_in_worktree()).await.unwrap();
    assert!(!kept.is_on_pr_head);
    assert_eq!(std::fs::read_to_string(&mine).unwrap(), "mine\n");
    assert_eq!(fixture.git(&made.root, &["rev-parse", "HEAD"]), before);

    std::fs::remove_file(&mine).unwrap();
    fixture.git(
        &fixture.main,
        &["worktree", "remove", made.root.to_str().unwrap()],
    );
    fixture.git(&fixture.main, &["branch", "--quiet", "-D", "fix"]);
    let mine = fixture.main.join("run.log");
    std::fs::write(&mine, "mine\n").unwrap();
    let refused = fixture.check_out(&fixture.fix_locally()).await;
    assert!(
        matches!(
            refused,
            Err(PullRequestCheckoutRefusal::UntrackedCollision(_))
        ),
        "{refused:?}"
    );
    assert_eq!(std::fs::read_to_string(&mine).unwrap(), "mine\n");
}
