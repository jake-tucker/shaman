//! Settings → Integrations: this machine's GitHub hosts, fed from fixtures
//! as the runtime would answer them, drawn master-detail on a wide panel
//! and drilled into on a narrow one, with the personal access token
//! subview, the quiet `gh` upgrade hint and the SSH aliases list editor.

use crossterm::event::{Event as InputEvent, KeyCode, KeyEvent, KeyModifiers};
use shaman::{
    protocol::{
        ForgeAdministration, ForgeAuthSource, ForgeErrorKind, ForgeHostConfig,
        ForgeHostDiagnostics, ForgeHostStatus, ForgeKind, ForgeSavedToken, ForgeStorageTier,
        ForgeTokenCheck, GhDiagnostics,
    },
    tui::{
        Application, ApplicationEvent, ApplicationTransition, CommandId, ForgeAnswer, ForgeAsk,
        SemanticCommandId,
    },
};
use shaman_client_model::integrations::{ForgeFailure, TokenText};

use crate::tui_rendering::support::{
    buffer_rows, connected_application, rendered_application_buffer, workspace_dir,
};

/// Wide enough for the panel to split.
const WIDE: (u16, u16) = (140, 32);
/// Too narrow for it to.
const NARROW: (u16, u16) = (90, 30);

fn host(name: &str) -> ForgeHostDiagnostics {
    ForgeHostDiagnostics {
        status: ForgeHostStatus {
            kind: ForgeKind::GitHub,
            host: name.to_owned(),
            enabled: true,
            authenticated: false,
            viewer_login: None,
            rate_limited_until: None,
        },
        configured: false,
        config: ForgeHostConfig::default(),
        auth_source: None,
        environment_variable: None,
        saved_token: None,
        problem: Some(ForgeErrorKind::NotConfigured),
    }
}

fn signed_in(name: &str, login: &str, source: ForgeAuthSource) -> ForgeHostDiagnostics {
    let mut diagnostics = host(name);
    diagnostics.status.authenticated = true;
    diagnostics.status.viewer_login = Some(login.to_owned());
    diagnostics.auth_source = Some(source);
    diagnostics.problem = None;
    diagnostics
}

fn with_token(
    mut diagnostics: ForgeHostDiagnostics,
    tier: ForgeStorageTier,
) -> ForgeHostDiagnostics {
    diagnostics.saved_token = Some(ForgeSavedToken {
        hint: "ghp_…6789".to_owned(),
        storage_tier: tier,
        login: diagnostics.status.viewer_login.clone(),
    });
    diagnostics
}

fn custom(name: &str, login: &str) -> ForgeHostDiagnostics {
    ForgeHostDiagnostics {
        configured: true,
        ..signed_in(name, login, ForgeAuthSource::GhCli)
    }
}

fn gh(version: &str, upgrade_suggested: bool) -> GhDiagnostics {
    GhDiagnostics {
        installed: true,
        version: Some(version.to_owned()),
        upgrade_suggested,
    }
}

fn press(application: &mut Application, code: KeyCode) -> ApplicationTransition {
    application
        .handle_terminal_event(InputEvent::Key(KeyEvent::new(code, KeyModifiers::NONE)))
        .expect("handle a key")
}

fn type_text(application: &mut Application, text: &str) {
    for character in text.chars() {
        press(application, KeyCode::Char(character));
    }
}

fn answer(application: &mut Application, answer: ForgeAnswer) {
    application
        .handle_event(ApplicationEvent::Forge(answer))
        .expect("take what the forge answered");
}

fn screen(application: &Application, (width, height): (u16, u16)) -> Vec<String> {
    buffer_rows(&rendered_application_buffer(application, width, height))
}

fn joined(application: &Application, size: (u16, u16)) -> String {
    screen(application, size).join("\n")
}

fn row_with<'a>(rows: &'a [String], needle: &str) -> &'a str {
    rows.iter()
        .find(|row| row.contains(needle))
        .unwrap_or_else(|| panic!("{needle:?} is drawn:\n{}", rows.join("\n")))
}

/// A connected client with the settings panel open on Integrations, its read
/// of the hosts answered with `hosts` and `gh`.
fn integrations_showing(hosts: Vec<ForgeHostDiagnostics>, gh: GhDiagnostics) -> Application {
    let workspace = workspace_dir();
    let mut application = connected_application(workspace.path());
    application
        .handle_event(ApplicationEvent::Command(CommandId::InvokeSemantic(
            SemanticCommandId::SettingsIntegrationsOpen,
        )))
        .expect("open Integrations settings");
    assert_eq!(
        application.take_forge_asks(),
        [ForgeAsk::Administration],
        "arriving on the tab reads every host"
    );
    answer(
        &mut application,
        ForgeAnswer::Administration(Ok(Box::new(ForgeAdministration { hosts, gh }))),
    );
    application
}

fn two_hosts() -> Vec<ForgeHostDiagnostics> {
    vec![
        custom("ghe.example.com", "corp-me"),
        with_token(
            signed_in("github.com", "octocat", ForgeAuthSource::Settings),
            ForgeStorageTier::Keychain,
        ),
    ]
}

#[test]
fn a_wide_panel_lists_github_hosts_beside_the_focused_one() {
    let application = integrations_showing(two_hosts(), gh("2.81.0", false));
    let rows = screen(&application, WIDE);
    let text = rows.join("\n");

    // The heading and the focused host's name open both sides of one row.
    let heading = row_with(&rows, "GitHub hosts");
    assert!(
        heading.contains("github.com"),
        "the pane beside the list names the focused host: {heading:?}"
    );
    let dot_com = text.find("› ● github.com").expect("github.com is focused");
    let enterprise = text
        .find("● ghe.example.com")
        .expect("the custom host is listed");
    let add = text
        .find("+ Add GitHub host…")
        .expect("a host can be added");
    assert!(dot_com < enterprise && enterprise < add, "{text}");

    for shown in [
        "Signed in · @octocat",
        "Settings token (Keychain)",
        "Enabled",
        "Re-check",
        "Replace token…",
        "ghp_…6789",
        "Preferred gh user",
        "gh's active account",
        "SSH aliases",
        "Left/Right tabs",
        "Esc close",
    ] {
        assert!(text.contains(shown), "{shown:?} is drawn:\n{text}");
    }
    assert!(
        !text.contains("Remove host"),
        "github.com is never removed:\n{text}"
    );
    assert!(
        !text.contains("update gh"),
        "a current gh is not hinted at:\n{text}"
    );
}

#[test]
fn a_narrow_panel_drills_into_a_host_in_the_list_s_place_and_back_out() {
    let mut application = integrations_showing(two_hosts(), gh("2.81.0", false));
    let text = joined(&application, NARROW);
    assert!(text.contains("GitHub hosts") && text.contains("ghe.example.com"));
    assert!(
        !text.contains("Replace token…"),
        "a narrow panel shows the hosts alone:\n{text}"
    );

    press(&mut application, KeyCode::Enter);
    let text = joined(&application, NARROW);
    assert!(text.contains("← GitHub hosts"), "{text}");
    assert!(text.contains("Replace token…"), "{text}");
    assert!(text.contains("Settings token (Keychain)"), "{text}");
    assert!(
        !text.contains("ghe.example.com"),
        "the host stands in the list's place:\n{text}"
    );
    assert!(text.contains("Esc back"), "{text}");

    // Left steps back out rather than to another tab.
    press(&mut application, KeyCode::Left);
    let text = joined(&application, NARROW);
    assert!(text.contains("ghe.example.com") && text.contains("Integrations"));
    assert!(text.contains("Esc close"), "{text}");

    assert_eq!(
        press(&mut application, KeyCode::Esc),
        ApplicationTransition::Continue
    );
    assert!(
        !joined(&application, NARROW).contains("GitHub hosts"),
        "Esc on the hosts closes the panel"
    );
    assert!(application.take_forge_asks().is_empty());
}

#[test]
fn the_token_subview_masks_the_token_and_checks_it_before_saving() {
    let mut application = integrations_showing(
        vec![signed_in("github.com", "octocat", ForgeAuthSource::GhCli)],
        gh("2.81.0", false),
    );
    let text = joined(&application, WIDE);
    assert!(
        text.contains("gh CLI") && text.contains("Set token…"),
        "{text}"
    );

    press(&mut application, KeyCode::Enter);
    press(&mut application, KeyCode::Down);
    press(&mut application, KeyCode::Down);
    press(&mut application, KeyCode::Enter);
    let text = joined(&application, WIDE);
    assert!(
        text.contains("← Integrations / github.com / Personal access token"),
        "{text}"
    );
    assert!(
        text.contains("read:org"),
        "the scopes a token needs: {text}"
    );

    type_text(&mut application, "ghp_secret");
    let text = joined(&application, WIDE);
    assert!(text.contains("••••••••••"), "{text}");
    assert!(!text.contains("ghp_secret"), "a token is never drawn");
    assert!(text.contains("Enter check"), "{text}");

    press(&mut application, KeyCode::Enter);
    let asked = application.take_forge_asks();
    assert_eq!(
        asked,
        [ForgeAsk::CheckToken {
            host: "github.com".to_owned(),
            token: TokenText::new("ghp_secret"),
        }]
    );
    assert!(joined(&application, WIDE).contains("Checking the token…"));
    answer(
        &mut application,
        ForgeAnswer::TokenChecked {
            ask: asked[0].clone(),
            result: Err(ForgeFailure::new(
                Some(ForgeErrorKind::Unauthenticated),
                "Bad credentials",
            )),
        },
    );
    let text = joined(&application, WIDE);
    assert!(text.contains("didn't accept this token"), "{text}");
    assert!(!text.contains("401") && !text.contains("Bad credentials"));

    type_text(&mut application, "2");
    press(&mut application, KeyCode::Enter);
    let asked = application.take_forge_asks();
    answer(
        &mut application,
        ForgeAnswer::TokenChecked {
            ask: asked[0].clone(),
            result: Ok(ForgeTokenCheck {
                login: "octocat".to_owned(),
            }),
        },
    );
    let text = joined(&application, WIDE);
    assert!(
        text.contains("Signed in as @octocat — press Enter to save it"),
        "{text}"
    );
    assert!(text.contains("Enter save"), "{text}");

    press(&mut application, KeyCode::Enter);
    let asked = application.take_forge_asks();
    assert_eq!(
        asked,
        [ForgeAsk::SaveToken {
            host: "github.com".to_owned(),
            token: TokenText::new("ghp_secret2"),
        }]
    );
    answer(
        &mut application,
        ForgeAnswer::Host {
            ask: asked[0].clone(),
            result: Ok(Box::new(with_token(
                signed_in("github.com", "octocat", ForgeAuthSource::Settings),
                ForgeStorageTier::PrivateFile,
            ))),
        },
    );
    let text = joined(&application, WIDE);
    assert!(
        !text.contains("Personal access token"),
        "the subview closes"
    );
    assert!(text.contains("Settings token (Private file)"), "{text}");
    assert!(
        text.contains("Saved a token for github.com — signed in as @octocat"),
        "{text}"
    );
}

#[test]
fn a_saved_token_is_removed_from_its_subview_once_confirmed() {
    let mut application = integrations_showing(
        vec![with_token(
            signed_in("github.com", "octocat", ForgeAuthSource::Settings),
            ForgeStorageTier::Keychain,
        )],
        gh("2.81.0", false),
    );
    press(&mut application, KeyCode::Enter);
    press(&mut application, KeyCode::Down);
    press(&mut application, KeyCode::Down);
    press(&mut application, KeyCode::Enter);
    press(&mut application, KeyCode::Tab);
    press(&mut application, KeyCode::Enter);
    let text = joined(&application, WIDE);
    assert!(text.contains("Remove saved token") && text.contains("Enter to confirm"));
    assert!(application.take_forge_asks().is_empty());
    press(&mut application, KeyCode::Enter);
    assert_eq!(
        application.take_forge_asks(),
        [ForgeAsk::RemoveToken {
            host: "github.com".to_owned()
        }]
    );
}

#[test]
fn an_old_gh_is_hinted_at_quietly_in_the_host_pane() {
    let application = integrations_showing(
        vec![signed_in("github.com", "octocat", ForgeAuthSource::GhCli)],
        gh("2.40.1", true),
    );
    let text = joined(&application, WIDE);
    assert!(
        text.contains("gh 2.40.1 can't list every host it's signed in to"),
        "{text}"
    );
    assert!(text.contains("2.81.0"), "{text}");
}

#[test]
fn ssh_aliases_are_edited_in_the_list_editor_and_saved_through_the_host() {
    let mut diagnostics = custom("ghe.example.com", "corp-me");
    diagnostics.config.ssh_aliases = vec!["corp".to_owned()];
    let mut application = integrations_showing(
        vec![host("github.com"), diagnostics.clone()],
        gh("2.81.0", false),
    );
    press(&mut application, KeyCode::Down);
    press(&mut application, KeyCode::Enter);
    for _ in 0..4 {
        press(&mut application, KeyCode::Down);
    }
    press(&mut application, KeyCode::Enter);
    let text = joined(&application, WIDE);
    assert!(
        text.contains("SSH aliases") && text.contains("corp"),
        "{text}"
    );

    // An alias with a user in it is refused where it stands, and nothing
    // is saved.
    press(&mut application, KeyCode::Down);
    type_text(&mut application, "git@work");
    press(&mut application, KeyCode::Enter);
    let text = joined(&application, WIDE);
    assert!(text.contains("isn't an SSH alias"), "{text}");
    assert!(application.take_forge_asks().is_empty());

    for _ in 0.."git@work".len() {
        press(&mut application, KeyCode::Backspace);
    }
    type_text(&mut application, "gh-work");
    press(&mut application, KeyCode::Enter);
    let asked = application.take_forge_asks();
    assert_eq!(
        asked,
        [ForgeAsk::PutHost {
            host: "ghe.example.com".to_owned(),
            config: ForgeHostConfig {
                enabled: true,
                preferred_user: None,
                ssh_aliases: vec!["corp".to_owned(), "gh-work".to_owned()],
            },
        }]
    );
    diagnostics.config.ssh_aliases = vec!["corp".to_owned(), "gh-work".to_owned()];
    answer(
        &mut application,
        ForgeAnswer::Host {
            ask: asked[0].clone(),
            result: Ok(Box::new(diagnostics)),
        },
    );
    let text = joined(&application, WIDE);
    assert!(text.contains("corp, gh-work"), "{text}");
    assert!(
        !text.contains("Add an alias"),
        "the editor closes once the aliases are saved:\n{text}"
    );
}

#[test]
fn a_custom_host_is_removed_only_after_asking_twice_more() {
    let mut application = integrations_showing(
        vec![host("github.com"), custom("ghe.example.com", "me")],
        gh("2.81.0", false),
    );
    press(&mut application, KeyCode::Down);
    press(&mut application, KeyCode::Enter);
    press(&mut application, KeyCode::Up);
    let text = joined(&application, WIDE);
    assert!(text.contains("› Remove host"), "{text}");
    press(&mut application, KeyCode::Enter);
    assert!(joined(&application, WIDE).contains("Remove ghe.example.com? Press again to confirm"));
    press(&mut application, KeyCode::Enter);
    assert!(joined(&application, WIDE).contains("This forgets ghe.example.com's settings"));
    assert!(application.take_forge_asks().is_empty());
    press(&mut application, KeyCode::Enter);
    assert_eq!(
        application.take_forge_asks(),
        [ForgeAsk::RemoveHost {
            host: "ghe.example.com".to_owned()
        }]
    );
}

#[test]
fn the_hosts_keys_toggle_recheck_and_walk_the_tabs() {
    let mut application = integrations_showing(two_hosts(), gh("2.81.0", false));
    press(&mut application, KeyCode::Char('r'));
    assert_eq!(
        application.take_forge_asks(),
        [ForgeAsk::Recheck {
            host: "github.com".to_owned()
        }]
    );
    let rows = screen(&application, WIDE);
    assert!(row_with(&rows, "› ● github.com").contains("Checking…"));

    press(&mut application, KeyCode::Down);
    press(&mut application, KeyCode::Char(' '));
    assert!(matches!(
        application.take_forge_asks().as_slice(),
        [ForgeAsk::PutHost { host, config }] if host == "ghe.example.com" && !config.enabled
    ));

    press(&mut application, KeyCode::Right);
    let text = joined(&application, WIDE);
    assert!(
        !text.contains("GitHub hosts"),
        "Right walks on to the next tab"
    );
    // The run loop drains the asks after every event, as here.
    assert!(application.take_forge_asks().is_empty());
    press(&mut application, KeyCode::Left);
    assert_eq!(
        application.take_forge_asks(),
        [ForgeAsk::Administration],
        "arriving again reads the hosts again"
    );
}

#[test]
fn adding_a_host_judges_its_name_as_typed() {
    let mut application = integrations_showing(two_hosts(), gh("2.81.0", false));
    press(&mut application, KeyCode::Up);
    press(&mut application, KeyCode::Enter);
    let text = joined(&application, WIDE);
    assert!(text.contains("← Integrations / Add GitHub host"), "{text}");
    type_text(&mut application, "https://x");
    assert!(joined(&application, WIDE).contains("Enter a host name, like ghe.example.com"));
    for _ in 0.."https://x".len() {
        press(&mut application, KeyCode::Backspace);
    }
    type_text(&mut application, "corp.example");
    press(&mut application, KeyCode::Enter);
    assert_eq!(
        application.take_forge_asks(),
        [ForgeAsk::PutHost {
            host: "corp.example".to_owned(),
            config: ForgeHostConfig::default(),
        }]
    );
}

/// Every word the tab draws is ordinary sentence case: no domain term is
/// capitalised for being one.
#[test]
fn the_tab_reads_in_sentence_case() {
    let mut application = integrations_showing(two_hosts(), gh("2.40.1", true));
    let mut drawn = joined(&application, WIDE);
    press(&mut application, KeyCode::Down);
    press(&mut application, KeyCode::Enter);
    drawn.push_str(&joined(&application, WIDE));
    drawn.push_str(&joined(&application, NARROW));
    press(&mut application, KeyCode::Down);
    press(&mut application, KeyCode::Down);
    press(&mut application, KeyCode::Enter);
    drawn.push_str(&joined(&application, WIDE));
    for capitalised in [
        " Host",
        " Forge",
        "Access Token",
        "Settings Token",
        " Session",
        " Workspace",
        " Remote",
        "Personal Access",
        "Identity",
        "SSH Aliases",
        "Re-Check",
    ] {
        assert!(
            !drawn.contains(capitalised),
            "{capitalised:?} is drawn:\n{drawn}"
        );
    }
}
