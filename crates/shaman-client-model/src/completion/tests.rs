use std::path::{Path, PathBuf};

use shaman_protocol::{ExecutionDirectory, ProviderId, SkillCatalogCapabilities};

use super::*;
use crate::commands::descriptor;

/// The names of the slash commands `query` offers, in the order offered.
fn offered(query: &str) -> Vec<&'static str> {
    command_matches(query)
        .into_iter()
        .map(|id| {
            descriptor(id)
                .slash
                .expect("a completion offers slash commands")
                .name
        })
        .collect()
}

/// The commands `query`'s list opens on, before it is scrolled.
fn opening(query: &str) -> Vec<&'static str> {
    let mut names = offered(query);
    names.truncate(COMPLETION_ROWS);
    names
}

#[test]
fn the_slash_list_ranks_as_it_always_has() {
    assert_eq!(
        opening(""),
        [
            "aside", "browse", "compact", "context", "exit", "models", "new", "options", "connect",
            "pair"
        ]
    );
    assert_eq!(
        opening("s"),
        [
            "serve", "settle", "sidebar", "sessions", "settings", "sidekick", "issues", "context",
            "metrics", "update"
        ]
    );
    assert_eq!(
        opening("mo"),
        [
            "models",
            "move",
            "options",
            "connect",
            "pair",
            "relay",
            "new",
            "export-visual",
            "compact",
            "metrics"
        ]
    );
    assert_eq!(
        opening("se"),
        [
            "serve", "settle", "sessions", "settings", "themes", "models", "links", "unsettle",
            "browse", "exit"
        ]
    );
    assert_eq!(
        opening("comp"),
        ["compact", "new", "commit-push", "commit-push-pr", "options"]
    );
    assert_eq!(
        opening("pa"),
        [
            "pair",
            "compact",
            "workspace",
            "peers",
            "serve",
            "browse",
            "connect",
            "questions",
            "issues",
            "onboarding"
        ]
    );
    assert_eq!(
        opening("x"),
        ["exit", "export-visual", "context", "worktree", "compact"]
    );
    assert_eq!(opening("export"), ["export-visual"]);
    assert_eq!(opening("exit"), ["exit", "worktree", "export-visual"]);
    assert_eq!(opening("approvals"), ["posture"], "found by its alias");
    assert!(opening("zzzz").is_empty());
}

#[test]
fn an_empty_slash_list_offers_every_command_and_opens_with_pairing_in_view() {
    let empty = offered("");
    let (opening, rest) = empty.split_at(COMPLETION_ROWS);
    // Onboarding, the metrics view and `/move` wait past the rows the list
    // opens on, each just after the one it follows, so none pushes Pairing
    // out of them.
    assert!(opening.contains(&"pair"));
    for later in ["onboarding", "metrics", "move"] {
        assert!(rest.contains(&later), "{later}: {rest:?}");
    }
}

#[test]
fn desktop_slash_completions_omit_terminal_only_commands_and_include_metrics_and_onboarding() {
    for query in ["", "connect", "pair", "serve", "relay", "themes"] {
        let names: Vec<_> = command_matches_for(ClientKind::Desktop, query)
            .into_iter()
            .map(|id| descriptor(id).slash.expect("slash").name)
            .collect();
        if matches!(query, "relay" | "connect" | "pair" | "serve") {
            assert!(names.contains(&query));
        }
        assert!(!names.contains(&"themes"));
    }
    let metrics_names: Vec<_> = command_matches_for(ClientKind::Desktop, "metrics")
        .into_iter()
        .map(|id| descriptor(id).slash.expect("slash").name)
        .collect();
    assert!(
        metrics_names.contains(&"metrics"),
        "desktop slash completion for \"metrics\" includes /metrics: {metrics_names:?}"
    );
    let onboarding_matches: Vec<_> = command_matches_for(ClientKind::Desktop, "onboarding")
        .into_iter()
        .map(|id| descriptor(id).slash.expect("slash").name)
        .collect();
    assert!(
        onboarding_matches.contains(&"onboarding"),
        "desktop slash completion must offer /onboarding: {onboarding_matches:?}"
    );
}

#[test]
fn a_slash_list_opens_only_for_a_single_word_draft_with_the_caret_at_its_end() {
    assert_eq!(slash_trigger("/", 1), Some(("", 0..1)));
    assert_eq!(slash_trigger("/mod", 4), Some(("mod", 0..4)));
    assert_eq!(slash_trigger("/mod", 2), None, "the caret is inside it");
    assert_eq!(slash_trigger("/mod el", 7), None);
    assert_eq!(slash_trigger("/mod\n", 5), None);
    assert_eq!(slash_trigger("mod", 3), None);
}

#[test]
fn a_skill_list_opens_on_a_dollar_that_can_begin_an_invocation() {
    assert_eq!(skill_trigger("$", 1), Some(("", 0..1)));
    assert_eq!(skill_trigger("use $rev", 8), Some(("rev", 4..8)));
    assert_eq!(skill_trigger("use $rev now", 6), Some(("r", 4..6)));
    assert_eq!(skill_trigger("use $rev now", 12), None, "past the token");
    assert_eq!(skill_trigger("cost a$5", 8), None, "hard against a word");
    assert_eq!(skill_trigger("plain", 5), None);
    assert_eq!(skill_trigger("$é", 2), None, "inside a character");
}

fn root() -> PathBuf {
    Path::new(if cfg!(windows) { r"C:\" } else { "/" }).to_owned()
}

fn skill(name: &str, description: &str) -> SkillDescriptor {
    SkillDescriptor {
        id: SkillId::new(format!("{name}-id")),
        name: name.to_owned(),
        description: description.to_owned(),
        scope: None,
    }
}

fn catalog(status: SkillCatalogStatus, max_distinct_invocations: Option<u32>) -> SkillCatalog {
    SkillCatalog {
        provider: ProviderId::new("codex"),
        execution_directory: ExecutionDirectory {
            path: root().join("workspace"),
        },
        skills: vec![
            skill("review", "Read the diff and say what is wrong"),
            skill("lint", "Run the linters"),
            skill("release", "Cut a release"),
        ],
        capabilities: SkillCatalogCapabilities {
            max_distinct_invocations,
            supported_deliveries: Vec::new(),
        },
        status,
    }
}

fn names(skills: &[SkillDescriptor]) -> Vec<&str> {
    skills.iter().map(|skill| skill.name.as_str()).collect()
}

#[test]
fn a_fresh_catalog_offers_its_skills_by_name_before_description() {
    let fresh = catalog(SkillCatalogStatus::Fresh { warning: None }, None);

    // Both names begin with the query, the shorter nearer it; lint's
    // description carries its letters apart, so it comes last.
    let completion = skill_completion("re", Some(&fresh), &HashSet::new());
    assert_eq!(names(&completion.offered), ["review", "release", "lint"]);
    assert!(completion.stale.is_empty());
    assert!(completion.disabled.is_empty());
    assert_eq!(completion.message, None);

    // A query no name or description carries offers nothing of it.
    let completion = skill_completion("l", Some(&fresh), &HashSet::new());
    assert_eq!(names(&completion.offered), ["lint", "release"]);
    let completion = skill_completion("diff", Some(&fresh), &HashSet::new());
    assert_eq!(names(&completion.offered), ["review"]);
}

#[test]
fn a_fresh_catalog_says_its_warning_beside_its_skills() {
    let fresh = catalog(
        SkillCatalogStatus::Fresh {
            warning: Some("Two skills share a name".to_owned()),
        },
        None,
    );

    let completion = skill_completion("", Some(&fresh), &HashSet::new());
    assert_eq!(completion.offered.len(), 3);
    assert_eq!(
        completion.message.as_deref(),
        Some("Two skills share a name")
    );
}

#[test]
fn a_catalog_not_fresh_offers_nothing_to_choose_and_says_why() {
    let no_skills = HashSet::new();

    let completion = skill_completion("", None, &no_skills);
    assert!(completion.offered.is_empty());
    assert_eq!(completion.message.as_deref(), Some("Loading skills…"));

    let loading = catalog(SkillCatalogStatus::Loading, None);
    let completion = skill_completion("", Some(&loading), &no_skills);
    assert_eq!(completion.message.as_deref(), Some("Loading skills…"));

    let refreshing = catalog(SkillCatalogStatus::Refreshing, None);
    let completion = skill_completion("rev", Some(&refreshing), &no_skills);
    assert!(completion.offered.is_empty());
    assert_eq!(names(&completion.stale), ["review"]);
    assert_eq!(completion.message.as_deref(), Some("Refreshing skills…"));

    let stale = catalog(
        SkillCatalogStatus::Stale {
            message: "codex is not answering".to_owned(),
        },
        None,
    );
    let completion = skill_completion("rev", Some(&stale), &no_skills);
    assert!(completion.offered.is_empty());
    assert_eq!(names(&completion.stale), ["review"]);
    assert_eq!(
        completion.message.as_deref(),
        Some("Skills unavailable · codex is not answering")
    );

    let unavailable = catalog(
        SkillCatalogStatus::Unavailable {
            message: "no skills here".to_owned(),
        },
        None,
    );
    let completion = skill_completion("rev", Some(&unavailable), &no_skills);
    assert!(completion.offered.is_empty());
    assert!(completion.stale.is_empty());
    assert_eq!(
        completion.message.as_deref(),
        Some("Skills unavailable · no skills here")
    );

    let unknown = catalog(SkillCatalogStatus::Unknown, None);
    let completion = skill_completion("rev", Some(&unknown), &no_skills);
    assert!(completion.offered.is_empty());
    assert_eq!(
        completion.message.as_deref(),
        Some("Skills stand in a way this Shaman does not know")
    );
}

#[test]
fn a_draft_at_its_providers_limit_is_offered_only_the_skills_it_already_invokes() {
    let fresh = catalog(SkillCatalogStatus::Fresh { warning: None }, Some(1));
    let bound = HashSet::from([SkillId::new("review-id")]);

    let completion = skill_completion("re", Some(&fresh), &bound);
    assert_eq!(names(&completion.offered), ["review"]);
    assert_eq!(names(&completion.disabled), ["release", "lint"]);

    // Short of the limit, everything stays on offer.
    let roomy = catalog(SkillCatalogStatus::Fresh { warning: None }, Some(2));
    let completion = skill_completion("re", Some(&roomy), &bound);
    assert_eq!(names(&completion.offered), ["review", "release", "lint"]);
    assert!(completion.disabled.is_empty());
}

#[test]
fn a_skill_completion_offers_every_match_past_the_rows_shown_at_once() {
    let mut many = catalog(SkillCatalogStatus::Fresh { warning: None }, None);
    many.skills = (0..COMPLETION_ROWS + 3)
        .map(|index| skill(&format!("skill-{index:02}"), "A skill"))
        .collect();

    let completion = skill_completion("skill", Some(&many), &HashSet::new());
    assert_eq!(completion.offered.len(), COMPLETION_ROWS + 3);
    assert_eq!(completion.offered[0].name, "skill-00");
    assert_eq!(completion.offered[COMPLETION_ROWS + 2].name, "skill-12");
}

#[test]
fn references_replace_the_qualified_token_at_a_boundary_only() {
    for token in [
        "#",
        "#auth",
        "app#",
        "tools#19",
        "org/app#bug",
        "tools#fix the menu",
    ] {
        let text = format!("α {token}");
        assert_eq!(
            super::reference_trigger(&text, text.len()),
            Some((token, 3..text.len()))
        );
    }
    for text in [
        "##",
        "foo##123",
        "#123 ordinary prose",
        "# a heading",
        "https://example.com/a#42",
        "dir/path/name#1",
        "x=#123",
        "`#123",
    ] {
        assert_eq!(super::reference_trigger(text, text.len()), None, "{text}");
    }
}
