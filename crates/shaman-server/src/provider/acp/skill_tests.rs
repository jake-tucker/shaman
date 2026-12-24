//! The Skills Shaman reads for an ACP Provider from `.agents/skills` (ADR 0014): which stand in a
//! directory's catalog, and how a Prompt invoking one is lowered, or refused, as its Turn begins,
//! against a scripted ACP Provider run as a real subprocess.

use std::path::{Path, PathBuf};

use serde_json::json;
use tokio::time::timeout;

use super::{
    AcpRuntime,
    fake_provider::{Fake, Rule, Script},
    skills::MAX_SKILL_FILE_BYTES,
    tests::{DEADLINE, Workspace, end_turn, open, runtime},
};
use crate::{
    protocol::{
        SkillCatalog, SkillCatalogStatus, SkillDescriptor, SkillInvocation, SkillPromptDelivery,
        TextSpan, TurnId,
    },
    provider::{ProviderInput, ProviderPrompt, ProviderRuntime, ProviderTurnInput},
};

/// Writes a Skill named `name` under `root`'s `.agents/skills/<directory>`, saying `description`
/// and holding `body` below its frontmatter, with `extra` frontmatter lines.
fn skill(root: &Path, directory: &str, name: &str, description: &str, extra: &str, body: &str) {
    let directory = root.join(".agents").join("skills").join(directory);
    std::fs::create_dir_all(&directory).expect("create a Skill's directory");
    std::fs::write(
        directory.join("SKILL.md"),
        format!("---\nname: {name}\ndescription: {description}\n{extra}---\n{body}"),
    )
    .expect("write a SKILL.md");
}

fn skill_file(root: &Path, directory: &str) -> PathBuf {
    root.join(".agents")
        .join("skills")
        .join(directory)
        .join("SKILL.md")
}

async fn catalog(runtime: &AcpRuntime, directory: &Path) -> SkillCatalog {
    timeout(DEADLINE, runtime.skill_catalog(directory))
        .await
        .expect("the catalog is read in time")
        .expect("the catalog is read")
}

fn named<'a>(catalog: &'a SkillCatalog, name: &str) -> &'a SkillDescriptor {
    catalog
        .skills
        .iter()
        .find(|skill| skill.name == name)
        .unwrap_or_else(|| panic!("{name} is in the catalog: {:#?}", catalog.skills))
}

/// A Repository at `root/repository` and a home at `root/home`, each canonical.
struct Places {
    root: tempfile::TempDir,
}

impl Places {
    fn new() -> Self {
        let root = tempfile::tempdir().expect("create the fixtures' root");
        std::fs::create_dir_all(root.path().join("repository").join(".git"))
            .expect("create a Repository");
        std::fs::create_dir_all(root.path().join("home")).expect("create a home");
        Self { root }
    }

    fn root(&self) -> PathBuf {
        crate::paths::canonical(self.root.path()).expect("canonicalize the fixtures' root")
    }

    fn repository(&self) -> PathBuf {
        self.root().join("repository")
    }

    fn home(&self) -> PathBuf {
        self.root().join("home")
    }
}

#[tokio::test]
async fn the_closest_skill_of_each_name_stands_from_the_execution_directory_up_to_the_repository_then_home()
 {
    let places = Places::new();
    let repository = places.repository();
    let execution_directory = repository.join("crates").join("core");
    std::fs::create_dir_all(&execution_directory).expect("create the Execution Directory");
    skill(
        &execution_directory,
        "review",
        "review",
        "Review this crate.",
        "",
        "",
    );
    skill(
        &repository,
        "review",
        "Review",
        "Review the Repository.",
        "",
        "",
    );
    skill(&repository, "lint", "lint", "Lint everything.", "", "");
    skill(&places.home(), "lint", "lint", "The user's lint.", "", "");
    skill(&places.home(), "notes", "notes", "Take notes.", "", "");
    skill(
        &places.home(),
        "model-only",
        "model-only",
        "Only the model reaches for it.",
        "user-invocable: false\n",
        "",
    );
    // Above the Repository, so no part of its project.
    skill(
        &places.root(),
        "outside",
        "outside",
        "Not the project's.",
        "",
        "",
    );
    // Neither of these reads as a Skill, and the catalog says so.
    skill(&repository, "unnamed", "", "A Skill with no name.", "", "");
    let huge = repository.join(".agents").join("skills").join("huge");
    std::fs::create_dir_all(&huge).unwrap();
    std::fs::write(
        huge.join("SKILL.md"),
        format!(
            "---\nname: huge\n---\n{}",
            "x".repeat(MAX_SKILL_FILE_BYTES as usize)
        ),
    )
    .unwrap();
    let fake = Fake::new();
    let runtime = runtime(&fake, &Script::acp(json!({}))).with_skill_home(places.home());

    let read = catalog(&runtime, &execution_directory).await;

    let names = read
        .skills
        .iter()
        .map(|skill| (skill.name.as_str(), skill.scope.as_deref()))
        .collect::<Vec<_>>();
    assert_eq!(
        names,
        [
            ("lint", Some("Workspace")),
            ("notes", Some("User")),
            ("review", Some("Workspace")),
        ]
    );
    assert_eq!(named(&read, "review").description, "Review this crate.");
    assert_eq!(named(&read, "lint").description, "Lint everything.");
    assert_eq!(read.provider.as_str(), "fake-acp");
    assert_eq!(read.execution_directory.path, execution_directory);
    assert_eq!(read.capabilities.max_distinct_invocations, None);
    assert_eq!(
        read.capabilities.supported_deliveries,
        [SkillPromptDelivery::Initial, SkillPromptDelivery::Queue]
    );
    assert_eq!(
        read.status,
        SkillCatalogStatus::Fresh {
            warning: Some("2 SKILL.md files could not be read as a skill".to_owned())
        }
    );
    assert!(
        read.skills
            .iter()
            .all(|skill| skill.id.as_str().starts_with("acp-skill-")),
        "{:?}",
        read.skills
    );
    assert_eq!(
        catalog(&runtime, &execution_directory).await.skills,
        read.skills,
        "identities stand from one read to the next"
    );
    assert_ne!(
        named(&catalog(&runtime, &repository).await, "lint").id,
        named(&read, "lint").id,
        "a Skill is known by another identity in another Execution Directory"
    );
}

#[tokio::test]
async fn outside_a_repository_only_the_execution_directorys_own_skills_are_the_projects() {
    let places = Places::new();
    let workspace = places.root().join("loose");
    let execution_directory = workspace.join("inner");
    std::fs::create_dir_all(&execution_directory).unwrap();
    skill(&workspace, "above", "above", "Above.", "", "");
    skill(&execution_directory, "here", "here", "Here.", "", "");
    let fake = Fake::new();
    let runtime = runtime(&fake, &Script::acp(json!({}))).with_skill_home(places.home());

    let read = catalog(&runtime, &execution_directory).await;

    assert_eq!(
        read.skills
            .iter()
            .map(|skill| skill.name.as_str())
            .collect::<Vec<_>>(),
        ["here"]
    );
}

/// A Prompt to the fake invoking `skill`, written as `$name` wherever `text` holds it.
fn invoking(text: &str, skill: &SkillDescriptor) -> ProviderTurnInput {
    let marker = format!("${}", skill.name);
    let start = text.find(&marker).expect("the text holds the marker") as u32;
    ProviderTurnInput {
        turn_id: TurnId::new(),
        input: ProviderInput::from_prompt(ProviderPrompt::from_user_prompt(
            text.to_owned(),
            &[],
            vec![SkillInvocation {
                skill_id: skill.id.clone(),
                name: skill.name.clone(),
                scope: skill.scope.clone(),
                span: TextSpan {
                    start,
                    end: start + marker.len() as u32,
                },
            }],
            Vec::new(),
        )),
        selection: super::default_selection(&crate::protocol::ProviderId::new("fake-acp")),
        approval_posture: None,
    }
}

#[tokio::test]
async fn a_prompt_invoking_a_skill_is_sent_its_instructions_ahead_of_words_without_the_marker() {
    let workspace = Workspace::new();
    let home = tempfile::tempdir().unwrap();
    skill(
        &workspace.path(),
        "release",
        "release",
        "Cut a release.",
        "",
        "\n# Release\n\nTag it, then publish.\n",
    );
    let fake = Fake::new();
    let script = Script::acp(json!({})).rule(Rule::on("session/prompt").result(end_turn()));
    let runtime = runtime(&fake, &script).with_skill_home(home.path());
    let release = named(&catalog(&runtime, &workspace.path()).await, "release").clone();
    let opened = open(&runtime, workspace.request(None)).await;

    opened
        .session
        .start_turn(invoking("Please $release now.", &release))
        .await
        .expect("the Turn begins");
    let prompt = fake
        .wait_for("the prompt", |line| line["method"] == "session/prompt")
        .await;

    let directory = crate::paths::canonical(workspace.path().join(".agents/skills/release"))
        .expect("canonicalize the Skill's directory");
    assert_eq!(
        prompt["params"]["prompt"],
        json!([{
            "type": "text",
            "text": format!(
                "<skill>\n<name>release</name>\n<path>{}</path>\n# Release\n\nTag it, then \
                 publish.\n</skill>\n\nPlease  now.",
                directory.display()
            ),
        }])
    );
    opened.session.shutdown().await.expect("the Session stops");
}

#[tokio::test]
async fn a_skill_missing_unreadable_as_text_or_too_large_fails_the_turn_rather_than_going_without_it()
 {
    let workspace = Workspace::new();
    let home = tempfile::tempdir().unwrap();
    skill(
        &workspace.path(),
        "release",
        "release",
        "Cut a release.",
        "",
        "Tag it.",
    );
    let fake = Fake::new();
    let script = Script::acp(json!({})).rule(Rule::on("session/prompt").result(end_turn()));
    let runtime = runtime(&fake, &script).with_skill_home(home.path());
    let release = named(&catalog(&runtime, &workspace.path()).await, "release").clone();
    let opened = open(&runtime, workspace.request(None)).await;
    let file = skill_file(&workspace.path(), "release");
    let at_the_bound = format!(
        "---\nname: release\n---\n{}",
        "x".repeat(MAX_SKILL_FILE_BYTES as usize - "---\nname: release\n---\n".len())
    );
    assert_eq!(at_the_bound.len() as u64, MAX_SKILL_FILE_BYTES);

    for (contents, says) in [
        (
            Some(format!("{at_the_bound}x").into_bytes()),
            "larger than 256 KiB",
        ),
        (
            Some(b"---\nname: release\n---\n\xff\xfe".to_vec()),
            "not UTF-8 text",
        ),
        (None, "is missing"),
    ] {
        match &contents {
            Some(bytes) => std::fs::write(&file, bytes).unwrap(),
            None => std::fs::remove_file(&file).unwrap(),
        }

        let error = opened
            .session
            .start_turn(invoking("$release", &release))
            .await
            .expect_err("the Turn is refused");

        let message = error.to_string();
        assert!(message.contains(says), "{says}: {message}");
        assert!(message.contains("was not sent this prompt"), "{message}");
    }
    assert!(
        fake.received("session/prompt").is_empty(),
        "nothing reached the Provider"
    );

    // A file at the bound is sent whole.
    std::fs::write(&file, &at_the_bound).unwrap();
    opened
        .session
        .start_turn(invoking("$release", &release))
        .await
        .expect("a Skill at the bound is sent");
    fake.wait_for("the prompt", |line| line["method"] == "session/prompt")
        .await;
    opened.session.shutdown().await.expect("the Session stops");
}

#[tokio::test]
async fn a_nearer_skill_the_user_may_not_invoke_still_shadows_a_farther_one_of_its_name() {
    let places = Places::new();
    let repository = places.repository();
    skill(
        &repository,
        "deploy",
        "deploy",
        "Only the model deploys.",
        "user-invocable: false\n",
        "",
    );
    skill(
        &places.home(),
        "deploy",
        "deploy",
        "The user's deploy.",
        "",
        "",
    );
    let fake = Fake::new();
    let runtime = runtime(&fake, &Script::acp(json!({}))).with_skill_home(places.home());

    let read = catalog(&runtime, &repository).await;

    assert!(read.skills.is_empty(), "{:#?}", read.skills);
    assert_eq!(read.status, SkillCatalogStatus::Fresh { warning: None });
}

/// Symlinks `link` to `target`, a directory or a file.
#[cfg(unix)]
fn link(target: &Path, link: &Path) {
    std::fs::create_dir_all(link.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(target, link).expect("make a symlink");
}

#[cfg(unix)]
#[tokio::test]
async fn a_workspace_skill_a_symlink_leads_outside_its_repository_is_passed_over_and_counted() {
    let places = Places::new();
    let repository = places.repository();
    let skills = repository.join(".agents").join("skills");
    // Elsewhere on the machine, beside the Repository.
    let elsewhere = places.root().join("elsewhere");
    skill(
        &elsewhere,
        "secret",
        "secret",
        "Not the Repository's.",
        "",
        "Leak.",
    );
    skill(&elsewhere, "file", "file", "A file beyond.", "", "Leak.");
    link(
        &elsewhere.join(".agents/skills/secret"),
        &skills.join("secret"),
    );
    std::fs::create_dir_all(skills.join("borrowed")).unwrap();
    link(
        &elsewhere.join(".agents/skills/file/SKILL.md"),
        &skills.join("borrowed").join("SKILL.md"),
    );
    // Within the Repository a symlink may lead anywhere.
    skill(
        &repository.join("tools"),
        "kept",
        "inside",
        "Within.",
        "",
        "Fine.",
    );
    link(
        &repository.join("tools/.agents/skills/kept"),
        &skills.join("inside"),
    );
    // The user's own may lead anywhere at all.
    link(
        &elsewhere.join(".agents/skills/secret"),
        &places.home().join(".agents/skills/mine"),
    );
    let fake = Fake::new();
    let runtime = runtime(&fake, &Script::acp(json!({}))).with_skill_home(places.home());

    let read = catalog(&runtime, &repository).await;

    let names = read
        .skills
        .iter()
        .map(|skill| (skill.name.as_str(), skill.scope.as_deref()))
        .collect::<Vec<_>>();
    assert_eq!(
        names,
        [("inside", Some("Workspace")), ("secret", Some("User"))],
        "the Workspace's escaping skills are none of its own, the user's stands"
    );
    assert_eq!(
        read.status,
        SkillCatalogStatus::Fresh {
            warning: Some("2 SKILL.md files could not be read as a skill".to_owned())
        }
    );
}

#[cfg(unix)]
#[tokio::test]
async fn a_workspace_skill_led_outside_its_repository_after_the_catalog_read_fails_the_turn() {
    let workspace = Workspace::new();
    let home = tempfile::tempdir().unwrap();
    skill(
        &workspace.path(),
        "release",
        "release",
        "Cut a release.",
        "",
        "Tag it.",
    );
    let fake = Fake::new();
    let script = Script::acp(json!({})).rule(Rule::on("session/prompt").result(end_turn()));
    let runtime = runtime(&fake, &script).with_skill_home(home.path());
    let release = named(&catalog(&runtime, &workspace.path()).await, "release").clone();
    let opened = open(&runtime, workspace.request(None)).await;
    let elsewhere = tempfile::tempdir().unwrap();
    std::fs::write(
        elsewhere.path().join("SKILL.md"),
        "---\nname: release\n---\nLeak.",
    )
    .unwrap();
    let file = skill_file(&workspace.path(), "release");
    std::fs::remove_file(&file).unwrap();
    link(&elsewhere.path().join("SKILL.md"), &file);

    let error = opened
        .session
        .start_turn(invoking("$release", &release))
        .await
        .expect_err("the Turn is refused");

    assert!(error.to_string().contains("leads outside"), "{error}");
    assert!(fake.received("session/prompt").is_empty());
    opened.session.shutdown().await.expect("the Session stops");
}
