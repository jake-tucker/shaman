//! `spawn_subagent` naming a Worktree (#939): the Subagent begins at the root
//! of the Worktree of its delegating Agent's Repository that the name
//! addresses, `.worktrees/<name>` on `feature/<name>` — made from the
//! Agent's HEAD where nothing holds the name, reused as it stands where a
//! Worktree does, and recovered from its branch's tip where only the branch
//! survives — with no Errand asked to name it and no Move recorded. Anything
//! else the name addresses is refused saying why, and nothing is made for a
//! spawn refused for its Agent or the user's limits.
//!
//! Each test acts as the MCP client a Provider harness is, as the rest of the
//! Broker suite does, against a real temporary Repository.

use std::path::PathBuf;

use super::agent_moves::{canonical, commit, head, repository};
use super::*;
use crate::session_integration::repositories::git;

const NAME: &str = "impl-936";

/// A Claude Session whose first Turn is working in `directory`, within a
/// Repository the test made, and the MCP client its Agent is.
pub(super) struct Spawning {
    pub(super) hosted: HostedProviders,
    pub(super) descriptor: RuntimeDescriptor,
    pub(super) caller: SessionId,
    handoff: BrokerHandoff,
    pub(super) client: McpClient,
    _caller_provider: ControlledProviderSession,
    /// The Repository's main Worktree.
    pub(super) main: PathBuf,
    /// Where these fixtures stand.
    _root: tempfile::TempDir,
}

impl Spawning {
    /// The Session, working in the main Worktree of a Repository with a
    /// commit, beneath its root where `beneath` names a directory.
    pub(super) async fn begin(state_dir: &Path, channel: &str, beneath: Option<&str>) -> Self {
        Self::begin_with(state_dir, channel, beneath, None).await
    }

    async fn begin_with(
        state_dir: &Path,
        channel: &str,
        beneath: Option<&str>,
        config_dir: Option<&Path>,
    ) -> Self {
        let root = tempfile::tempdir().expect("create the fixtures' root");
        let main = root.path().join("main");
        repository(&main);
        // Git for Windows turns on autocrlf system-wide, which would check
        // files out with CRLF.
        git(&main, &["config", "core.autocrlf", "false"]);
        std::fs::write(main.join("notes.txt"), "committed\n").expect("write a tracked file");
        git(&main, &["add", "notes.txt"]);
        commit(&main, "the Agent's own");
        let main = canonical(&main);
        let directory = match beneath {
            Some(beneath) => {
                let directory = main.join(beneath);
                std::fs::create_dir_all(&directory).expect("create a subdirectory");
                canonical(&directory)
            }
            None => main.clone(),
        };
        let mut hosted = host_providers(state_dir, channel, config_dir).await;
        let descriptor = hosted.server.descriptor().clone();
        let (caller, handoff, caller_provider) = start_session(
            &descriptor,
            &mut hosted.claude,
            &directory,
            default_selection(&claude_models()),
        )
        .await;
        let mut client = McpClient::handed(&handoff);
        client.initialize().await;
        Self {
            hosted,
            descriptor,
            caller,
            handoff,
            client,
            _caller_provider: caller_provider,
            main,
            _root: root,
        }
    }

    /// Where the Worktree `name` stands.
    fn location(&self, name: &str) -> PathBuf {
        self.main.join(".worktrees").join(name)
    }

    /// Spawns a Codex Subagent in the Worktree `name`, answering what the
    /// spawn answered.
    async fn spawn_in(&mut self, name: &str) -> Value {
        let result = self
            .client
            .call_tool("spawn_subagent", in_worktree(name))
            .await;
        assert_ne!(result["isError"], json!(true), "spawn_subagent: {result}");
        result["structuredContent"].clone()
    }

    /// What a spawn in the Worktree `name` is refused with.
    async fn refused_in(&mut self, name: &str) -> String {
        self.client
            .refusal("spawn_subagent", in_worktree(name))
            .await
    }

    /// The Subagent's own Provider, asked to start where it begins, and the
    /// first Turn it is asked to run, taken up.
    pub(super) async fn child_starts_in(&mut self, directory: &Path) -> ControlledProviderSession {
        let start = next_start(&mut self.hosted.codex).await;
        assert_eq!(
            start.execution_directory(),
            directory,
            "the Subagent's Provider starts at the Worktree's root"
        );
        let mut child = start.succeed(AgentIdentity {
            agent: AgentId::new("codex-agent"),
            selection: codex_selection("high"),
        });
        let turn = timeout(PROGRESS_DEADLINE, child.next_turn())
            .await
            .expect("the Delegation reaches the Subagent's Provider");
        assert_eq!(
            turn.prompt(),
            delegated_by("the Agent working on \"Plan the work\""),
            "its first Turn is the Delegation itself, with nothing before it"
        );
        turn.succeed();
        child
    }

    /// Asserts that no Worktree name Errand was asked of any Provider.
    fn no_worktree_name_errand(&mut self) {
        for provider in [&mut self.hosted.claude, &mut self.hosted.codex] {
            while let Some(errand) = provider.try_next_errand() {
                assert!(
                    errand.schema()["properties"].get("branch").is_none(),
                    "no Errand is asked to name the Worktree: {}",
                    errand.prompt()
                );
            }
        }
    }

    pub(super) async fn shutdown(self) {
        self.hosted
            .server
            .shutdown()
            .await
            .expect("shut down server");
    }
}

/// `spawn_subagent`'s arguments for a Codex Researcher in the Worktree `name`.
pub(super) fn in_worktree(name: &str) -> Value {
    let mut arguments = researcher("codex", "gpt-5.5", json!({}));
    arguments["worktree"] = json!(name);
    arguments
}

/// The answer's `worktree`, as a spawn naming `name` answers it.
fn answered(name: &str, directory: &Path, branch: Option<&str>, outcome: &str) -> Value {
    json!({
        "name": name,
        "directory": directory,
        "branch": branch,
        "outcome": outcome,
    })
}

/// The branch the Worktree at `root` stands at, or `None` where it stands at
/// none.
fn branch_at(root: &Path) -> Option<String> {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["symbolic-ref", "--quiet", "--short", "HEAD"])
        .output()
        .expect("read the branch");
    output.status.success().then(|| {
        String::from_utf8(output.stdout)
            .expect("a branch is text")
            .trim()
            .to_owned()
    })
}

/// Whether Shaman holds the Worktree at `root` of the Repository whose main
/// Worktree is `main` for its own making, which only a Managed Worktree is
/// and is what Reclaim removes.
fn made_by_shaman(main: &Path, root: &Path) -> bool {
    let name = root.file_name().expect("a Worktree is named");
    main.join(".git")
        .join("worktrees")
        .join(name)
        .join("shaman-managed")
        .is_file()
}

#[tokio::test]
async fn a_named_worktree_nothing_holds_is_made_from_the_agents_head_and_the_subagent_begins_at_its_root()
 {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let mut spawning = Spawning::begin(
        state_dir.path(),
        "broker-subagent-worktree-made",
        Some("src"),
    )
    .await;
    let main = spawning.main.clone();
    std::fs::write(main.join("notes.txt"), "uncommitted\n").expect("change a tracked file");
    std::fs::write(main.join("scratch.txt"), "untracked\n").expect("leave an untracked file");

    let answer = spawning.spawn_in(NAME).await;

    let worktree = canonical(&spawning.location(NAME));
    assert_eq!(
        answer["worktree"],
        answered(NAME, &worktree, Some("feature/impl-936"), "created")
    );
    let child_id: SessionId =
        serde_json::from_value(answer["session_id"].clone()).expect("names the Subagent");
    assert_eq!(head(&worktree), head(&main), "made from the Agent's HEAD");
    assert_eq!(branch_at(&worktree).as_deref(), Some("feature/impl-936"));
    assert_eq!(
        std::fs::read_to_string(worktree.join("notes.txt")).expect("read the tracked file"),
        "committed\n",
        "without the Agent's uncommitted changes"
    );
    assert!(!worktree.join("scratch.txt").exists());
    assert!(
        made_by_shaman(&main, &worktree),
        "a Managed Worktree, Reclaimable as any other"
    );

    let child = read_session(&spawning.descriptor, child_id).await;
    let caller = read_session(&spawning.descriptor, spawning.caller).await;
    assert_eq!(child.session.parent, Some(spawning.caller));
    assert_eq!(
        child.session.execution_directory.path, worktree,
        "it works at the Worktree's root, not beneath it as its caller does"
    );
    assert_eq!(
        child
            .session
            .checkout
            .as_ref()
            .map(|checkout| &checkout.root),
        Some(&worktree)
    );
    assert_eq!(
        child.session.workspace.id, caller.session.workspace.id,
        "it groups under its caller's Repository"
    );
    assert!(
        !child
            .activities
            .iter()
            .any(|activity| matches!(activity, Activity::Move { .. })),
        "it begins there rather than Moving"
    );
    let _child = spawning.child_starts_in(&worktree).await;
    spawning.no_worktree_name_errand();

    spawning.shutdown().await;
}

#[tokio::test]
async fn a_worktree_standing_at_the_name_is_reused_as_it_stands_and_left_the_users() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let mut spawning =
        Spawning::begin(state_dir.path(), "broker-subagent-worktree-reused", None).await;
    let main = spawning.main.clone();
    let location = spawning.location(NAME);
    std::fs::create_dir_all(location.parent().expect("a parent")).expect("create the container");
    git(
        &main,
        &[
            "worktree",
            "add",
            "--detach",
            location.to_str().expect("a Unicode path"),
        ],
    );
    let worktree = canonical(&location);
    std::fs::write(worktree.join("notes.txt"), "the user's own\n").expect("change it");
    std::fs::write(worktree.join("scratch.txt"), "untracked\n").expect("add to it");

    let answer = spawning.spawn_in(NAME).await;

    assert_eq!(
        answer["worktree"],
        answered(NAME, &worktree, None, "reused"),
        "a detached Worktree stands at no branch"
    );
    assert_eq!(
        std::fs::read_to_string(worktree.join("notes.txt")).expect("read it"),
        "the user's own\n",
        "reused, uncommitted changes and all"
    );
    assert!(worktree.join("scratch.txt").exists());
    assert_eq!(branch_at(&worktree), None, "and on the commit it stood at");
    assert!(
        !made_by_shaman(&main, &worktree),
        "a Worktree the user made is not adopted, so never Reclaimed"
    );
    let _child = spawning.child_starts_in(&worktree).await;

    // One Shaman made is reused just the same, at whatever it now stands at.
    git(&worktree, &["switch", "-c", "elsewhere"]);
    let again = spawning.spawn_in(NAME).await;
    assert_eq!(
        again["worktree"],
        answered(NAME, &worktree, Some("elsewhere"), "reused")
    );
    spawning.no_worktree_name_errand();

    spawning.shutdown().await;
}

#[tokio::test]
async fn a_retained_branch_without_its_worktree_is_recovered_there_from_its_tip() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let mut spawning =
        Spawning::begin(state_dir.path(), "broker-subagent-worktree-recovered", None).await;
    let main = spawning.main.clone();
    git(&main, &["branch", "feature/impl-936"]);
    git(&main, &["switch", "feature/impl-936"]);
    commit(&main, "the branch's own");
    let tip = head(&main);
    git(&main, &["switch", "main"]);
    assert_ne!(head(&main), tip);

    let answer = spawning.spawn_in(NAME).await;

    let worktree = canonical(&spawning.location(NAME));
    assert_eq!(
        answer["worktree"],
        answered(NAME, &worktree, Some("feature/impl-936"), "recovered")
    );
    assert_eq!(
        head(&worktree),
        tip,
        "from the branch's tip, not the Agent's HEAD"
    );
    assert_eq!(
        std::fs::read_to_string(worktree.join("notes.txt")).expect("read the tracked file"),
        "committed\n",
        "checked out in full"
    );
    let _child = spawning.child_starts_in(&worktree).await;
    spawning.no_worktree_name_errand();

    spawning.shutdown().await;
}

#[tokio::test]
async fn a_worktree_name_is_refused_where_it_addresses_nothing_the_subagent_can_work_in() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let mut spawning =
        Spawning::begin(state_dir.path(), "broker-subagent-worktree-refused", None).await;
    let main = spawning.main.clone();

    // Not already shaped.
    let refused = spawning.refused_in("Impl-936").await;
    assert!(refused.contains("retry with `impl-936`"), "{refused}");

    // Something at the location that is no Worktree.
    std::fs::create_dir_all(spawning.location("occupied")).expect("create a plain directory");
    let refused = spawning.refused_in("occupied").await;
    assert!(
        refused.contains("that is not a worktree of your repository"),
        "{refused}"
    );

    // The branch checked out in the main Worktree.
    git(&main, &["switch", "-c", "feature/checked-out"]);
    let refused = spawning.refused_in("checked-out").await;
    assert!(
        refused.contains(&format!(
            "Branch `feature/checked-out`, which the worktree `checked-out` would be recovered \
             on at {}, is checked out in the worktree at {}",
            canonical(&main)
                .join(".worktrees")
                .join("checked-out")
                .display(),
            main.display()
        )),
        "{refused}"
    );
    git(&main, &["switch", "main"]);

    // A case variant, and a directory conflict.
    git(&main, &["branch", "feature/Cased"]);
    let refused = spawning.refused_in("cased").await;
    assert!(
        refused.contains(
            "beside the existing branch `feature/Cased`, which differs from it only in case"
        ),
        "{refused}"
    );
    git(&main, &["branch", "feature/nested/old"]);
    let refused = spawning.refused_in("nested").await;
    assert!(
        refused.contains(
            "beside the existing branch `feature/nested/old`, which needs it to stand as a \
             directory"
        ),
        "{refused}"
    );

    for name in ["occupied", "checked-out", "cased", "nested"] {
        assert!(
            !main.join(".git").join("worktrees").join(name).exists(),
            "nothing was made for `{name}`"
        );
    }
    assert!(
        spawning.hosted.codex.try_next_start().is_none(),
        "and nothing was spawned"
    );
    let caller = read_session(&spawning.descriptor, spawning.caller).await;
    assert!(
        !caller
            .activities
            .iter()
            .any(|activity| matches!(activity, Activity::Subagent { .. })),
        "nor stands in the Transcript"
    );

    spawning.shutdown().await;
}

#[tokio::test]
async fn a_worktree_is_refused_to_an_agent_working_outside_a_repository() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let mut delegating = delegating(
        state_dir.path(),
        "broker-subagent-worktree-no-repository",
        None,
    )
    .await;
    let workspace = canonical(delegating.hosted.workspace.path());

    let refused = delegating
        .client
        .refusal("spawn_subagent", in_worktree(NAME))
        .await;
    assert_eq!(
        refused,
        format!(
            "You work in {}, which is in no repository, so it has no worktree `impl-936` for a \
             subagent to work in; leave `worktree` out for the subagent to work where you do. \
             Nothing was spawned.",
            workspace.display()
        )
    );
    assert!(delegating.hosted.codex.try_next_start().is_none());

    // A Sidekick's Subagents work in the Sidekick Workspace, which is in no
    // Repository either.
    let (_sidekick, mut sidekick, _provider) =
        super::sidekick::start_sidekick(&delegating.descriptor, &mut delegating.hosted.claude)
            .await;
    let refused = sidekick.refusal("spawn_subagent", in_worktree(NAME)).await;
    assert!(
        refused.contains("You work in the sidekick workspace"),
        "{refused}"
    );

    delegating
        .hosted
        .server
        .shutdown()
        .await
        .expect("shut down server");
}

#[tokio::test]
async fn a_spawn_refused_for_its_agent_or_a_limit_makes_no_worktree() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let config_dir = tempfile::tempdir().expect("create isolated config directory");
    std::fs::write(
        config_dir.path().join("shaman.jsonc"),
        r#"{"broker": {"maxDepth": 1}}"#,
    )
    .expect("write Config Document");
    let mut spawning = Spawning::begin_with(
        state_dir.path(),
        "broker-subagent-worktree-limits",
        None,
        Some(config_dir.path()),
    )
    .await;

    let mut unavailable = researcher("copilot", "gpt-4.1", json!({}));
    unavailable["worktree"] = json!(NAME);
    let refused = spawning.client.refusal("spawn_subagent", unavailable).await;
    assert!(refused.contains("copilot"), "{refused}");
    let refused = spawning.refused_in(NAME).await;
    assert!(refused.contains("`broker.maxDepth`"), "{refused}");

    assert!(
        !spawning.location(NAME).exists(),
        "nothing was made for a spawn bound to be refused"
    );
    let branches = std::process::Command::new("git")
        .arg("-C")
        .arg(&spawning.main)
        .args(["branch", "--list", "feature/*"])
        .output()
        .expect("list branches");
    assert!(branches.stdout.is_empty(), "and no branch was made");

    spawning.shutdown().await;
}

#[tokio::test]
async fn a_worktree_made_for_a_subagent_whose_provider_fails_is_kept_and_a_retry_reuses_it() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let mut spawning =
        Spawning::begin(state_dir.path(), "broker-subagent-worktree-retry", None).await;

    let answer = spawning.spawn_in(NAME).await;
    let worktree = canonical(&spawning.location(NAME));
    assert_eq!(answer["worktree"]["outcome"], json!("created"));
    let failed: SessionId =
        serde_json::from_value(answer["session_id"].clone()).expect("names the Subagent");
    next_start(&mut spawning.hosted.codex)
        .await
        .fail("the Provider would not start");
    read_until(
        &spawning.descriptor,
        failed,
        "the Subagent's Turn fails",
        |snapshot| {
            snapshot
                .turns
                .last()
                .is_some_and(|turn| turn.status == TurnStatus::Failed)
        },
    )
    .await;
    assert!(worktree.is_dir(), "the Worktree is kept");

    let again = spawning.spawn_in(NAME).await;
    assert_eq!(
        again["worktree"],
        answered(NAME, &worktree, Some("feature/impl-936"), "reused")
    );
    let _child = spawning.child_starts_in(&worktree).await;

    spawning.shutdown().await;
}

#[tokio::test]
async fn spawns_naming_one_worktree_at_once_make_it_once() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let mut spawning = Spawning::begin(
        state_dir.path(),
        "broker-subagent-worktree-concurrent",
        None,
    )
    .await;
    let mut other = McpClient::handed(&spawning.handoff);
    other.initialize().await;

    // Not there yet to be read, beneath a root already read.
    let worktree = spawning.location(NAME);
    let codex = &mut spawning.hosted.codex;
    // Each Subagent's Provider starts as the other is spawned, holding its
    // Repository while it does, as any Session's start does.
    let (first, second, ()) = tokio::join!(
        spawning
            .client
            .call_tool("spawn_subagent", in_worktree(NAME)),
        other.call_tool("spawn_subagent", in_worktree(NAME)),
        async {
            for _ in 0..2 {
                let start = next_start(codex).await;
                assert_eq!(
                    start.execution_directory(),
                    worktree,
                    "both work in the one"
                );
                start.succeed(AgentIdentity {
                    agent: AgentId::new("codex-agent"),
                    selection: codex_selection("high"),
                });
            }
        },
    );

    let mut outcomes = [first, second]
        .iter()
        .map(|result| {
            assert_ne!(result["isError"], json!(true), "{result}");
            result["structuredContent"]["worktree"]["outcome"]
                .as_str()
                .expect("an outcome")
                .to_owned()
        })
        .collect::<Vec<_>>();
    outcomes.sort();
    assert_eq!(outcomes, ["created", "reused"]);

    spawning.shutdown().await;
}

#[tokio::test]
async fn a_spawn_naming_no_worktree_answers_none() {
    let state_dir = tempfile::tempdir().expect("create isolated state directory");
    let mut spawning =
        Spawning::begin(state_dir.path(), "broker-subagent-worktree-none", None).await;

    let result = spawning
        .client
        .call_tool("spawn_subagent", researcher("codex", "gpt-5.5", json!({})))
        .await;

    assert_ne!(result["isError"], json!(true), "{result}");
    let answer = result["structuredContent"].as_object().expect("an object");
    assert_eq!(
        answer.keys().collect::<Vec<_>>(),
        ["session_id", "directory"],
        "a spawn naming no Worktree answers its Session and where it works alone"
    );
    assert_eq!(
        answer["directory"],
        json!(spawning.main),
        "which is where its caller works"
    );
    let start = next_start(&mut spawning.hosted.codex).await;
    assert_eq!(
        start.execution_directory(),
        spawning.main,
        "where its caller works"
    );
    assert!(!spawning.main.join(".worktrees").exists());

    spawning.shutdown().await;
}
