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
use shaman_client_model::integrations::{ForgeFailure, HostAct, TokenText};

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
        discovered: true,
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
        discovered: false,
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

/// The answer the runtime gives `ask`, which carries no token.
fn host_answer(
    ask: &ForgeAsk,
    result: Result<Box<ForgeHostDiagnostics>, ForgeFailure>,
) -> ForgeAnswer {
    let (host, act) = match ask {
        ForgeAsk::Recheck { host } => (host, HostAct::Recheck),
        ForgeAsk::PutHost { host, .. } => (host, HostAct::Put),
        ForgeAsk::SaveToken { host, .. } => (host, HostAct::SaveToken),
        other => panic!("{other:?} is answered with no host"),
    };
    ForgeAnswer::Host {
        host: host.clone(),
        act,
        result,
    }
}

fn check_answer(ask: &ForgeAsk, result: Result<ForgeTokenCheck, ForgeFailure>) -> ForgeAnswer {
    let ForgeAsk::CheckToken { host, check, .. } = ask else {
        panic!("{ask:?} checks no token");
    };
    ForgeAnswer::TokenChecked {
        host: host.clone(),
        check: *check,
        result,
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
    let application = connected_application(workspace.path());
    showing(application, hosts, gh)
}

/// [`integrations_showing`] on a Session clock reading `clock`, in
/// milliseconds, which the test moves.
fn integrations_showing_at(
    clock: &std::sync::Arc<std::sync::atomic::AtomicU64>,
    hosts: Vec<ForgeHostDiagnostics>,
) -> Application {
    let workspace = workspace_dir();
    let clock = clock.clone();
    let application = connected_application(workspace.path()).with_session_clock(move || {
        shaman::protocol::SessionTimestamp(clock.load(std::sync::atomic::Ordering::SeqCst))
    });
    showing(application, hosts, gh("2.81.0", false))
}

fn showing(
    mut application: Application,
    hosts: Vec<ForgeHostDiagnostics>,
    gh: GhDiagnostics,
) -> Application {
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
        keychain_badge().as_str(),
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
    assert!(text.contains(keychain_badge().as_str()), "{text}");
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
            check: 1,
        }]
    );
    assert!(joined(&application, WIDE).contains("Checking the token…"));
    answer(
        &mut application,
        check_answer(
            &asked[0].clone(),
            Err(ForgeFailure::new(
                Some(ForgeErrorKind::Unauthenticated),
                "Bad credentials",
            )),
        ),
    );
    let text = joined(&application, WIDE);
    assert!(text.contains("didn't accept this token"), "{text}");
    assert!(!text.contains("401") && !text.contains("Bad credentials"));

    type_text(&mut application, "2");
    press(&mut application, KeyCode::Enter);
    let asked = application.take_forge_asks();
    answer(
        &mut application,
        check_answer(
            &asked[0].clone(),
            Ok(ForgeTokenCheck {
                login: "octocat".to_owned(),
            }),
        ),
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
        host_answer(
            &asked[0].clone(),
            Ok(Box::new(with_token(
                signed_in("github.com", "octocat", ForgeAuthSource::Settings),
                ForgeStorageTier::PrivateFile,
            ))),
        ),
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
        host_answer(&asked[0].clone(), Ok(Box::new(diagnostics))),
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
            !drawn.replace("Remote access", "").contains(capitalised),
            "{capitalised:?} is drawn:\n{drawn}"
        );
    }
}

/// Where `needle` is drawn at `size`, which a click lands on.
fn position(application: &Application, size: (u16, u16), needle: &str) -> (u16, u16) {
    crate::tui_rendering::support::text_position(
        &rendered_application_buffer(application, size.0, size.1),
        needle,
    )
}

/// Clicks where `needle` is drawn on a frame of `size`, which is the frame
/// the click resolves against.
fn click_on(application: &mut Application, size: (u16, u16), needle: &str) {
    let (column, row) = position(application, size, needle);
    crate::tui_rendering::support::click_mouse(
        application,
        crossterm::event::MouseEvent {
            kind: crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Left),
            column,
            row,
            modifiers: KeyModifiers::NONE,
        },
    )
    .expect("handle a click");
}

/// A host's row, the row adding one, and a host's item each take the focus
/// when pointed at, as the arrows would give it, and a click never acts.
#[test]
fn rows_and_items_take_the_focus_when_clicked() {
    for size in [WIDE, NARROW] {
        let mut application = integrations_showing(two_hosts(), gh("2.81.0", false));
        click_on(&mut application, size, "ghe.example.com");
        let text = joined(&application, size);
        assert!(
            text.contains("› ● ghe.example.com"),
            "{size:?}:
{text}"
        );
        assert!(
            application.take_forge_asks().is_empty(),
            "pointing at a host acts on nothing"
        );

        click_on(&mut application, size, "+ Add GitHub host…");
        assert!(
            joined(&application, size).contains("› + Add GitHub host…"),
            "{size:?}"
        );
    }

    let mut application = integrations_showing(two_hosts(), gh("2.81.0", false));
    click_on(&mut application, WIDE, "SSH aliases");
    let text = joined(&application, WIDE);
    assert!(text.contains("› SSH aliases"), "{text}");
    assert!(
        text.contains("Esc back"),
        "the keys are on the host's items"
    );
    assert!(application.take_forge_asks().is_empty());
    press(&mut application, KeyCode::Enter);
    assert!(
        joined(&application, WIDE).contains("Add an alias"),
        "Enter opens the item clicked"
    );
}

/// A host paused for its rate limit wakes the run loop only when the
/// countdown drawn next reads differently, and only while one is drawn: the
/// presentation tick is never armed for it.
#[test]
fn a_rate_limit_drawn_wakes_the_loop_when_its_countdown_changes() {
    let mut limited = signed_in("github.com", "octocat", ForgeAuthSource::GhCli);
    limited.problem = Some(ForgeErrorKind::RateLimited {
        retry_at: Some(shaman::protocol::SessionTimestamp(
            shaman::protocol::SessionTimestamp::now().0 + 4 * 60_000,
        )),
        secondary: false,
    });
    let mut application = integrations_showing(vec![limited], gh("2.81.0", false));
    let text = joined(&application, WIDE);
    assert!(
        text.contains("GitHub rate limit reached — resuming in 4m"),
        "{text}"
    );
    assert!(!application.wants_spinner(), "no tick runs for a countdown");
    let wait = application
        .integrations_wakeup()
        .expect("the countdown drawn wakes the loop");
    assert!(
        wait <= std::time::Duration::from_secs(60),
        "it next reads differently within the minute: {wait:?}"
    );

    // A narrow panel listing the hosts draws no countdown, and so wakes
    // nothing for one.
    joined(&application, NARROW);
    assert_eq!(application.integrations_wakeup(), None);

    press(&mut application, KeyCode::Esc);
    application.take_forge_asks();
    joined(&application, WIDE);
    assert_eq!(application.integrations_wakeup(), None, "a closed panel");
}

/// What the reader types into a subview, a token above all, never shows in
/// a command's `Debug`.
#[test]
fn typed_text_is_never_logged() {
    let typed = CommandId::Integrations(shaman::tui::IntegrationsInputCommand::Insert(
        shaman::tui::TypedText::new("ghp_typed_secret"),
    ));
    assert!(!format!("{typed:?}").contains("ghp_typed_secret"));
}

/// Before the Server has answered, github.com is listed but offers nothing
/// it is configured by, so Space puts no default configuration over the one
/// the Server keeps.
#[test]
fn github_com_unread_offers_nothing_it_is_configured_by() {
    let workspace = workspace_dir();
    let mut application = connected_application(workspace.path());
    application
        .handle_event(ApplicationEvent::Command(CommandId::InvokeSemantic(
            SemanticCommandId::SettingsIntegrationsOpen,
        )))
        .expect("open Integrations settings");
    assert_eq!(application.take_forge_asks(), [ForgeAsk::Administration]);
    press(&mut application, KeyCode::Char(' '));
    assert!(application.take_forge_asks().is_empty());
    press(&mut application, KeyCode::Enter);
    let text = joined(&application, WIDE);
    assert!(
        text.contains("Re-check") && text.contains("Set token…"),
        "{text}"
    );
    assert!(
        !text.contains("Enabled") && !text.contains("SSH aliases"),
        "{text}"
    );
}

/// A countdown whose next change came between the model being told the time
/// and the wakeup being armed is due at once, rather than never: the
/// countdown keeps running down.
#[test]
fn a_countdown_change_already_come_is_due_at_once() {
    use std::sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    };
    let start = 50_000_000;
    let clock = Arc::new(AtomicU64::new(start));
    let mut limited = signed_in("github.com", "octocat", ForgeAuthSource::GhCli);
    limited.problem = Some(ForgeErrorKind::RateLimited {
        retry_at: Some(shaman::protocol::SessionTimestamp(start + 4 * 60_000)),
        secondary: false,
    });
    let mut application = integrations_showing_at(&clock, vec![limited]);
    assert!(joined(&application, WIDE).contains("resuming in 4m"));
    assert_eq!(
        application.integrations_wakeup(),
        Some(std::time::Duration::from_secs(60))
    );

    // The minute passes before the model is told the time again.
    clock.store(start + 60_500, Ordering::SeqCst);
    assert_eq!(
        application.integrations_wakeup(),
        Some(std::time::Duration::ZERO),
        "a moment come is due now"
    );
    application.take_forge_asks();
    assert!(joined(&application, WIDE).contains("resuming in 3m"));
    assert_eq!(
        application.integrations_wakeup(),
        Some(std::time::Duration::from_millis(59_500))
    );
}

fn aliases_editor_on(application: &mut Application) {
    press(application, KeyCode::Down);
    press(application, KeyCode::Enter);
    for _ in 0..4 {
        press(application, KeyCode::Down);
    }
    press(application, KeyCode::Enter);
    assert!(joined(application, WIDE).contains("Add an alias"));
}

/// Aliases that may not be saved now say why in the list editor itself, and
/// what a save that failed said is not said again by a later answer.
#[test]
fn an_alias_save_refused_or_failed_is_said_in_the_editor_once() {
    let mut application = integrations_showing(
        vec![host("github.com"), custom("ghe.example.com", "me")],
        gh("2.81.0", false),
    );
    aliases_editor_on(&mut application);
    type_text(&mut application, "corp");
    // The host is gone by the time the aliases are saved.
    answer(
        &mut application,
        ForgeAnswer::Administration(Ok(Box::new(ForgeAdministration {
            hosts: vec![host("github.com")],
            gh: gh("2.81.0", false),
        }))),
    );
    press(&mut application, KeyCode::Enter);
    let text = joined(&application, WIDE);
    assert!(
        text.contains("ghe.example.com is no longer listed"),
        "the editor says why:
{text}"
    );
    assert!(application.take_forge_asks().is_empty());

    // A save the Server fails is said once; an answer after it says
    // nothing more of it once the reader has typed on.
    let mut application = integrations_showing(
        vec![host("github.com"), custom("ghe.example.com", "me")],
        gh("2.81.0", false),
    );
    aliases_editor_on(&mut application);
    type_text(&mut application, "corp");
    press(&mut application, KeyCode::Enter);
    let asked = application.take_forge_asks();
    answer(
        &mut application,
        host_answer(
            &asked[0],
            Err(ForgeFailure::new(None, "the settings could not be written")),
        ),
    );
    assert!(joined(&application, WIDE).contains("Couldn't save: the settings could not"));
    type_text(&mut application, "x");
    assert!(!joined(&application, WIDE).contains("Couldn't save"));
    answer(
        &mut application,
        ForgeAnswer::Administration(Ok(Box::new(ForgeAdministration {
            hosts: vec![host("github.com"), custom("ghe.example.com", "me")],
            gh: gh("2.81.0", false),
        }))),
    );
    assert!(
        !joined(&application, WIDE).contains("Couldn't save"),
        "an answer to something else says nothing of the failed save"
    );
}

/// The badge of a token kept in this machine's own credential store.
fn keychain_badge() -> String {
    format!(
        "Settings token ({})",
        shaman_client_model::integrations::CREDENTIAL_STORE
    )
}
