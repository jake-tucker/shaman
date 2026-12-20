use std::cell::Cell;
use std::rc::Rc;

use rune::{Key, KeyEvent, Mods, Runtime};
use shaman_client_model::commands::SemanticCommandId;
use shaman_client_model::integrations::{ForgeAsk, ForgeFailure, HostAct, Removal, TokenText};
use shaman_client_runtime::{Ask, Replies, RuntimeEvent, RuntimeRequest};
use shaman_protocol::{
    ForgeAuthSource, ForgeErrorKind, ForgeHostConfig, ForgeHostDiagnostics, ForgeStorageTier,
    ForgeTokenCheck, SessionTimestamp, SettingsDiagnostic, SettingsDiagnosticSeverity,
};

use super::detail::{
    AUTH_KEY, DETAIL_KEY, GH_HINT_KEY, IDENTITY_KEY, NOTICE_KEY, PROBLEM_KEY, REMOVAL_CANCEL_KEY,
    REMOVAL_CONFIRM_KEY, REMOVAL_KEY, REMOVAL_QUESTION_KEY, STANDING_TEXT_KEY, TITLE_KEY, item_key,
    value_key,
};
use super::sheets::{
    ADD_ALIAS_KEY, CANCEL_KEY, FIELD_KEY, GUIDANCE_KEY, REMOVE_TOKEN_CANCEL_KEY,
    REMOVE_TOKEN_CONFIRM_KEY, REMOVE_TOKEN_KEY, REMOVE_TOKEN_QUESTION_KEY, SAID_KEY,
    SAVED_TOKEN_KEY, SAVED_TOKEN_TIER_KEY, SUBMIT_KEY, SUBVIEW_KEY, alias_key, remove_alias_key,
};
use super::*;
use crate::fixtures::forge::{administration, custom, host, off, saved, signed_in};
use crate::run::Desktop;
use crate::settings::split::{LIST_PANE_WIDTH, TWO_COLUMN_FLOOR};
use crate::settings::{
    SETTINGS_BACK_KEY, SETTINGS_CLOSE_KEY, SETTINGS_FOOT_KEY, SETTINGS_RAIL_KEY,
    SETTINGS_SHEET_KEY, SETTINGS_TITLE_KEY, SETTINGS_WITHIN_KEY, nav_key, row_diagnostic_key,
};
use crate::testing::{
    NOW, Opening, a11y_node, answered, asked, element, find, hand, land, press, rect, running,
    settings_as, settings_snapshot_as, text_of, within,
};
use crate::window::SessionClock;

const BARE: Mods = Mods {
    shift: false,
    ctrl: false,
    alt: false,
    cmd: false,
    logo: false,
};

/// A window attached to a Server, standing on Settings → Integrations.
struct Tab {
    rt: Runtime<Window>,
    replies: Replies<Desktop>,
}

impl Tab {
    /// The tab as it opens, the hosts asked for and not yet read.
    fn opening() -> Tab {
        let mut rt = Opening::new().open().rt;
        let mut replies = running(&mut rt);
        asked(&mut replies);
        rt.update(|window, tx| window.open_integrations_settings(tx));
        let mut tab = Tab { rt, replies };
        tab.settle();
        assert_eq!(tab.asks(), [ForgeAsk::Administration]);
        tab
    }

    /// The tab, its Server having answered `hosts`.
    fn reading(hosts: Vec<ForgeHostDiagnostics>) -> Tab {
        let mut tab = Tab::opening();
        tab.read(hosts);
        tab
    }

    fn read(&mut self, hosts: Vec<ForgeHostDiagnostics>) {
        self.answer(ForgeAnswer::Administration(Ok(Box::new(administration(
            hosts, "2.81.0", false,
        )))));
    }

    fn settle(&mut self) {
        for _ in 0..6 {
            self.rt.frame(0.25);
        }
    }

    /// What the tab asked of the Forge since this was last asked, in order.
    fn asks(&mut self) -> Vec<ForgeAsk> {
        asked(&mut self.replies)
            .into_iter()
            .filter_map(|ask| match ask {
                Ask::Runtime(RuntimeRequest::Forge(ask)) => Some(ask),
                _ => None,
            })
            .collect()
    }

    fn answer(&mut self, answer: ForgeAnswer) {
        hand(&mut self.rt, RuntimeEvent::Forge(answer));
        self.settle();
    }

    fn answer_host(
        &mut self,
        act: HostAct,
        result: Result<ForgeHostDiagnostics, ForgeFailure>,
        host: &str,
    ) {
        self.answer(ForgeAnswer::Host {
            host: host.to_owned(),
            act,
            result: result.map(Box::new),
        });
    }

    fn press(&mut self, key: &str) {
        press(&mut self.rt, key);
        self.settle();
    }

    fn key(&mut self, key: Key) {
        self.rt.key(KeyEvent { key, mods: BARE });
        self.settle();
    }

    fn type_in(&mut self, text: &str) {
        for character in text.chars() {
            self.rt.key(KeyEvent {
                key: Key::Text(character.to_string()),
                mods: BARE,
            });
        }
        self.settle();
    }

    fn text(&self, key: &str) -> String {
        text_of(&self.rt, key)
    }

    fn shows(&self, key: &str) -> bool {
        find(&self.rt, key).is_some()
    }

    fn focused(&self) -> Option<String> {
        self.rt
            .elements()
            .into_iter()
            .find(|element| element.focused && !element.exiting)
            .and_then(|element| element.key)
    }

    /// The hosts listed, top to bottom.
    fn listed(&self) -> Vec<String> {
        within(&self.rt, LIST_ROWS_KEY)
            .into_iter()
            .filter(|element| element.role == "option")
            .filter_map(|element| element.label)
            .collect()
    }

    /// Opens `item`'s subview of the host `name`.
    fn open(&mut self, name: &str, item: HostItem) {
        self.press(&row_key(name));
        self.press(item_key(item));
        assert!(self.shows(SUBVIEW_KEY));
    }
}

fn failure(kind: ForgeErrorKind) -> ForgeFailure {
    ForgeFailure::new(Some(kind), "refused")
}

fn octocat() -> ForgeTokenCheck {
    ForgeTokenCheck {
        login: "octocat".to_owned(),
    }
}

// ---- Opening the tab ----

/// What an error's "Open Integrations settings" invokes opens Settings on the hosts, and asks how they stand, once.
#[test]
fn the_integrations_command_opens_settings_on_the_hosts() {
    let mut rt = Opening::new().open().rt;
    let mut replies = running(&mut rt);
    asked(&mut replies);
    rt.update(|window, tx| {
        assert!(window.run_command(SemanticCommandId::SettingsIntegrationsOpen, tx));
    });
    let mut tab = Tab { rt, replies };
    tab.settle();

    assert!(tab.shows(SETTINGS_SHEET_KEY));
    assert!(tab.shows(INTEGRATIONS_KEY));
    assert_eq!(tab.asks(), [ForgeAsk::Administration]);
    assert_eq!(tab.focused(), Some(row_key("github.com")));
    tab.settle();
    assert_eq!(tab.asks(), [], "a frame passing asks nothing more");
}

#[test]
fn the_rail_shows_the_tab_and_leaving_and_returning_reads_the_hosts_afresh() {
    let mut tab = Tab::reading(vec![host("github.com")]);
    tab.press(&nav_key(SettingGroup::Appearance));
    assert!(!tab.shows(INTEGRATIONS_KEY));
    assert_eq!(tab.asks(), []);
    tab.press(&nav_key(SettingGroup::Integrations));
    assert!(tab.shows(INTEGRATIONS_KEY));
    assert_eq!(tab.asks(), [ForgeAsk::Administration]);

    tab.key(Key::Escape);
    assert!(
        !tab.shows(SETTINGS_SHEET_KEY),
        "Escape shuts the sheet from the hosts"
    );
}

/// A Server answering afresh, or another Client changing the hosts, has them read again where they show.
#[test]
fn the_hosts_are_read_again_as_their_server_says_they_changed() {
    let mut tab = Tab::reading(vec![host("github.com")]);
    land(&mut tab.rt, answered());
    assert_eq!(tab.asks(), [ForgeAsk::Administration]);
    tab.read(vec![host("github.com")]);

    let changed = || {
        settings_as(|settings| {
            settings
                .forge
                .hosts
                .insert("ghe.example.com".to_owned(), ForgeHostConfig::default());
        })
    };
    land(&mut tab.rt, changed());
    assert_eq!(tab.asks(), [ForgeAsk::Administration]);
    tab.read(vec![host("github.com"), custom("ghe.example.com")]);
    land(&mut tab.rt, changed());
    assert_eq!(tab.asks(), [], "nothing of them changed");

    tab.press(SETTINGS_CLOSE_KEY);
    land(&mut tab.rt, settings_as(|_| {}));
    assert_eq!(tab.asks(), [], "no one looks at them");
}

// ---- The list ----

#[test]
fn the_hosts_stand_under_one_heading_github_com_first_over_what_adds_one() {
    let tab = Tab::reading(vec![
        custom("ghe.example.com"),
        signed_in(host("acme.ghe.com"), "octo-acme", ForgeAuthSource::GhCli),
        off(custom("git.lab.example")),
        saved(host("github.com"), "octocat", ForgeStorageTier::Keychain),
    ]);
    assert_eq!(tab.text(HEADING_KEY), "GitHub hosts");
    assert_eq!(
        tab.listed(),
        [
            "github.com",
            "acme.ghe.com",
            "ghe.example.com",
            "git.lab.example"
        ]
    );
    assert_eq!(tab.text(ADD_HOST_KEY), "+ Add GitHub host…");
    assert!(
        rect(&tab.rt, ADD_HOST_KEY).y >= rect(&tab.rt, LIST_KEY).bottom(),
        "pinned beneath the hosts"
    );

    // Each row says how its host stands, in words as well as by its dot, and which is turned off.
    let says = |name: &str| {
        let tree = tab.rt.accessibility_json();
        let node = a11y_node(&tree, &row_key(name)).expect("the row is in the tree");
        node["description"].as_str().unwrap_or_default().to_owned()
    };
    assert_eq!(says("github.com"), "Signed in");
    assert_eq!(says("ghe.example.com"), "Not signed in");
    assert_eq!(says("git.lab.example"), "Off");
    assert!(tab.shows(&dot_key("github.com")));
    assert!(tab.shows(&off_key("git.lab.example")));
    assert!(!tab.shows(&off_key("github.com")));
}

#[test]
fn the_list_stands_beside_the_detail_and_over_it_in_a_narrow_sheet() {
    let mut tab = Tab::reading(vec![host("github.com"), custom("ghe.example.com")]);
    let (list, detail) = (rect(&tab.rt, LIST_PANE_KEY), rect(&tab.rt, DETAIL_KEY));
    assert_eq!(list.w, LIST_PANE_WIDTH);
    assert_eq!(detail.x, list.right());
    assert_eq!(detail.y, list.y);
    assert!(
        !tab.shows(SETTINGS_FOOT_KEY),
        "the tab has no footer of its own"
    );

    tab.rt
        .update(|window, _| window.settings.preview_width = Some(520.0));
    tab.settle();
    let sheet = rect(&tab.rt, SETTINGS_SHEET_KEY);
    assert!(sheet.w < TWO_COLUMN_FLOOR);
    let (list, detail) = (rect(&tab.rt, LIST_PANE_KEY), rect(&tab.rt, DETAIL_KEY));
    assert!((list.w - detail.w).abs() < 1.0, "{list:?} {detail:?}");
    assert_eq!(detail.x, list.x);
    assert_eq!(detail.y, list.bottom());
    assert!(detail.h > 150.0, "the detail has room to be read");
    assert!(detail.bottom() <= sheet.bottom());

    // It works the same stacked: the host chosen fills the detail, and its subview takes the sheet.
    tab.press(&row_key("ghe.example.com"));
    assert_eq!(tab.text(TITLE_KEY), "ghe.example.com");
    tab.press(item_key(HostItem::Token));
    assert!(tab.shows(SUBVIEW_KEY));
    assert!(!tab.shows(SETTINGS_RAIL_KEY));
    let field = rect(&tab.rt, FIELD_KEY);
    assert!(field.x >= sheet.x && field.right() <= sheet.right());
}

#[test]
fn the_arrows_walk_the_hosts_and_space_turns_the_one_in_focus_on_or_off() {
    let mut tab = Tab::reading(vec![host("github.com"), custom("ghe.example.com")]);
    tab.key(Key::Up);
    assert_eq!(tab.focused(), Some(row_key("github.com")), "the first");
    tab.key(Key::Down);
    assert_eq!(tab.focused(), Some(row_key("ghe.example.com")));
    assert_eq!(tab.text(TITLE_KEY), "ghe.example.com");
    tab.key(Key::Down);
    assert_eq!(tab.focused(), Some(row_key("ghe.example.com")), "the last");

    tab.type_in(" ");
    assert_eq!(
        tab.asks(),
        [ForgeAsk::PutHost {
            host: "ghe.example.com".to_owned(),
            config: ForgeHostConfig {
                enabled: false,
                ..ForgeHostConfig::default()
            },
        }]
    );
}

#[test]
fn until_the_hosts_are_read_github_com_stands_alone_and_a_failed_read_may_be_tried_again() {
    let mut tab = Tab::opening();
    assert_eq!(tab.listed(), ["github.com"]);
    assert_eq!(tab.text(READING_KEY), "Reading GitHub hosts…");
    assert_eq!(tab.text(STANDING_TEXT_KEY), "Checking…");
    assert!(!tab.shows(AUTH_KEY), "no sign-in is known of yet");
    assert!(
        !tab.shows(item_key(HostItem::Enabled)),
        "nothing read is turned off"
    );

    tab.answer(ForgeAnswer::Administration(Err(ForgeFailure::new(
        None,
        "the server is busy",
    ))));
    assert_eq!(
        tab.text(READ_FAILED_KEY),
        "Couldn't read GitHub hosts: the server is busy"
    );
    tab.press(RETRY_KEY);
    assert_eq!(tab.asks(), [ForgeAsk::Administration]);
    tab.read(vec![host("github.com")]);
    assert!(!tab.shows(READ_FAILED_KEY));
    assert!(tab.shows(item_key(HostItem::Enabled)));
}

// ---- The host ----

/// Whom a host is signed in as, and from where: the saved token's badge says which store holds it.
#[test]
fn a_host_says_whom_it_is_signed_in_as_and_from_where() {
    let mut from_environment = signed_in(
        host("env.ghe.com"),
        "octo-env",
        ForgeAuthSource::Environment,
    );
    from_environment.environment_variable = Some("GH_TOKEN".to_owned());
    let mut tab = Tab::reading(vec![
        saved(host("github.com"), "octocat", ForgeStorageTier::Keychain),
        saved(
            custom("file.ghe.com"),
            "octo-file",
            ForgeStorageTier::PrivateFile,
        ),
        from_environment,
        signed_in(host("gh.ghe.com"), "octo-gh", ForgeAuthSource::GhCli),
        off(host("off.ghe.com")),
        host("none.ghe.com"),
    ]);
    for (name, identity, badge) in [
        ("github.com", Some("@octocat"), keychain_badge().as_str()),
        (
            "file.ghe.com",
            Some("@octo-file"),
            "Settings token (Private file)",
        ),
        ("env.ghe.com", Some("@octo-env"), "Environment (GH_TOKEN)"),
        ("gh.ghe.com", Some("@octo-gh"), "gh CLI"),
        ("off.ghe.com", None, "Not signed in"),
    ] {
        tab.press(&row_key(name));
        assert_eq!(tab.text(TITLE_KEY), name);
        assert_eq!(tab.text(AUTH_KEY), badge, "{name}");
        assert_eq!(
            find(&tab.rt, IDENTITY_KEY).and_then(|element| element.text),
            identity.map(str::to_owned),
            "{name}"
        );
    }
    tab.press(&row_key("none.ghe.com"));
    assert_eq!(tab.text(STANDING_TEXT_KEY), "Not signed in");
    assert!(!tab.shows(AUTH_KEY), "said once");
    assert_eq!(
        tab.text(PROBLEM_KEY),
        "GitHub at none.ghe.com isn't signed in on this machine"
    );
}

#[test]
fn the_switch_turns_a_host_off_and_on_as_its_server_answers() {
    let mut tab = Tab::reading(vec![host("github.com")]);
    let switch = item_key(HostItem::Enabled);
    assert_eq!(element(&tab.rt, switch).role, "switch");
    tab.press(switch);
    assert_eq!(
        tab.asks(),
        [ForgeAsk::PutHost {
            host: "github.com".to_owned(),
            config: ForgeHostConfig {
                enabled: false,
                ..ForgeHostConfig::default()
            },
        }]
    );
    tab.press(switch);
    assert_eq!(tab.asks(), [], "one change at a time");

    tab.answer_host(HostAct::Put, Ok(off(host("github.com"))), "github.com");
    assert_eq!(tab.text(STANDING_TEXT_KEY), "Off");
    assert!(tab.shows(&off_key("github.com")));

    tab.press(switch);
    assert_eq!(
        tab.asks(),
        [ForgeAsk::PutHost {
            host: "github.com".to_owned(),
            config: ForgeHostConfig::default(),
        }]
    );
    tab.answer_host(
        HostAct::Put,
        Err(ForgeFailure::new(None, "the file can't be written")),
        "github.com",
    );
    assert_eq!(
        tab.text(NOTICE_KEY),
        "Couldn't change github.com: the file can't be written"
    );
    assert_eq!(tab.text(STANDING_TEXT_KEY), "Off", "as the server has it");
}

#[test]
fn a_re_check_says_it_is_checking_until_it_is_answered() {
    let mut tab = Tab::reading(vec![host("github.com")]);
    let recheck = item_key(HostItem::Recheck);
    assert_eq!(tab.text(recheck), "Re-check");
    tab.press(recheck);
    assert_eq!(
        tab.asks(),
        [ForgeAsk::Recheck {
            host: "github.com".to_owned()
        }]
    );
    assert_eq!(tab.text(STANDING_TEXT_KEY), "Checking…");
    tab.press(recheck);
    assert_eq!(tab.asks(), [], "it is being checked");

    tab.answer_host(
        HostAct::Recheck,
        Ok(signed_in(
            host("github.com"),
            "octocat",
            ForgeAuthSource::GhCli,
        )),
        "github.com",
    );
    assert_eq!(tab.text(STANDING_TEXT_KEY), "Signed in");
    assert_eq!(tab.text(IDENTITY_KEY), "@octocat");
    assert_eq!(tab.text(recheck), "Re-check");
}

#[test]
fn an_old_gh_is_hinted_at_and_a_current_one_is_not() {
    let mut tab = Tab::reading(vec![host("github.com")]);
    assert!(!tab.shows(GH_HINT_KEY));
    tab.rt
        .update(|window, _| window.model.integrations_mut().read());
    tab.answer(ForgeAnswer::Administration(Ok(Box::new(administration(
        vec![host("github.com")],
        "2.63.0",
        true,
    )))));
    let hint = tab.text(GH_HINT_KEY);
    assert!(
        hint.contains("2.63.0") && hint.contains("2.81.0"),
        "it says which gh, and which would do: {hint}"
    );
}

/// What a Config Document said of `forge.hosts` that was no good stands with the hosts it is about.
#[test]
fn what_is_wrong_with_the_hosts_settings_is_said_over_them() {
    let mut tab = Tab::reading(vec![host("github.com")]);
    let strip = row_diagnostic_key("forge.hosts", 0);
    assert!(!tab.shows(&strip));
    land(
        &mut tab.rt,
        settings_snapshot_as(|snapshot| {
            snapshot.diagnostics.push(SettingsDiagnostic {
                file: crate::testing::absolute_root().join("shaman.jsonc"),
                key: Some("forge.hosts".to_owned()),
                message: "ignored a host that is no host name".to_owned(),
                severity: SettingsDiagnosticSeverity::Warning,
            });
        }),
    );
    tab.settle();
    assert!(
        tab.text(&strip)
            .ends_with("ignored a host that is no host name")
    );
}

/// The wait a rate limit leaves runs down on the Session clock, drawn again as it reads differently and not otherwise.
#[test]
fn a_rate_limit_counts_down_as_its_wait_runs() {
    let clock = Rc::new(Cell::new(NOW));
    let mut limited = signed_in(host("github.com"), "octocat", ForgeAuthSource::GhCli);
    limited.problem = Some(ForgeErrorKind::RateLimited {
        retry_at: Some(SessionTimestamp(NOW + 90_000)),
        secondary: false,
    });
    let mut tab = Tab::opening();
    let told = clock.clone();
    tab.rt
        .update(move |window, _| window.session_clock = SessionClock::at(told));
    tab.read(vec![limited]);
    assert_eq!(tab.text(STANDING_TEXT_KEY), "Rate limited");
    assert!(tab.text(PROBLEM_KEY).ends_with("resuming in 2m"));

    clock.set(NOW + 30_000);
    tab.settle();
    assert!(
        tab.text(PROBLEM_KEY).ends_with("resuming in 1m"),
        "{}",
        tab.text(PROBLEM_KEY)
    );
    clock.set(NOW + 60_000);
    tab.settle();
    assert!(tab.text(PROBLEM_KEY).ends_with("resuming in 30s"));
    clock.set(NOW + 90_000);
    tab.settle();
    assert!(tab.text(PROBLEM_KEY).ends_with("resuming now"));
}

// ---- The token ----

/// The token is typed masked in a subview of the sheet, said to be whose once its host says so, and saved only then.
#[test]
fn a_token_is_typed_masked_checked_live_and_then_saved() {
    let mut tab = Tab::reading(vec![host("github.com")]);
    assert_eq!(tab.text(item_key(HostItem::Token)), "Set token…");
    assert_eq!(tab.text(&value_key(HostItem::Token)), "None saved");
    tab.open("github.com", HostItem::Token);

    // In the sheet, not over it: the breadcrumb takes the header and the rail gives way.
    assert_eq!(tab.text(SETTINGS_BACK_KEY), "← Integrations");
    assert_eq!(tab.text(SETTINGS_WITHIN_KEY), "github.com");
    assert_eq!(tab.text(SETTINGS_TITLE_KEY), "Personal access token");
    assert!(!tab.shows(SETTINGS_RAIL_KEY));
    assert!(!tab.shows(LIST_KEY));
    let guidance = tab.text(GUIDANCE_KEY);
    assert!(
        guidance.contains("repo and read:org"),
        "it says which scopes: {guidance}"
    );
    assert!(!tab.shows(SAVED_TOKEN_KEY), "none is saved");
    assert_eq!(tab.focused().as_deref(), Some("input"), "ready to type");
    let form = a11y_node(&tab.rt.accessibility_json(), SUBVIEW_KEY)
        .expect("the subview is in the tree")["children"]
        .to_string();
    assert_eq!(
        form.matches("Personal access token").count(),
        1,
        "the field's name is read once: {form}"
    );

    assert_eq!(tab.text(SUBMIT_KEY), "Check token");
    tab.press(SUBMIT_KEY);
    assert_eq!(tab.asks(), [], "there is nothing to check yet");

    tab.press(FIELD_KEY);
    tab.type_in("ghp_secret");
    let drawn = format!("{:?}", tab.rt.elements());
    assert!(!drawn.contains("ghp_secret"), "no element shows the token");
    assert!(
        !tab.rt.accessibility_json().to_string().contains("ghp_"),
        "and no screen reader is told it"
    );

    tab.key(Key::Enter);
    let asks = tab.asks();
    let [
        ForgeAsk::CheckToken {
            host: named,
            token,
            check,
        },
    ] = asks.as_slice()
    else {
        panic!("the token is checked, not saved: {asks:?}");
    };
    assert_eq!(named, "github.com");
    assert_eq!(*token, TokenText::new("ghp_secret"));
    assert_eq!(tab.text(SAID_KEY), "Asking github.com whose token this is…");
    assert_eq!(tab.text(SUBMIT_KEY), "Checking…");

    tab.answer(ForgeAnswer::TokenChecked {
        host: "github.com".to_owned(),
        check: *check,
        result: Ok(octocat()),
    });
    assert_eq!(
        tab.text(SAID_KEY),
        "github.com knows this token as @octocat"
    );
    assert_eq!(tab.text(SUBMIT_KEY), "Save token");
    assert_eq!(tab.asks(), [], "it is saved only as the reader says");

    tab.press(SUBMIT_KEY);
    assert_eq!(
        tab.asks(),
        [ForgeAsk::SaveToken {
            host: "github.com".to_owned(),
            token: TokenText::new("ghp_secret"),
        }]
    );
    tab.answer_host(
        HostAct::SaveToken,
        Ok(saved(
            host("github.com"),
            "octocat",
            ForgeStorageTier::Keychain,
        )),
        "github.com",
    );
    assert!(!tab.shows(SUBVIEW_KEY));
    assert_eq!(
        tab.text(NOTICE_KEY),
        "Saved a token for github.com — signed in as @octocat"
    );
    assert_eq!(tab.text(AUTH_KEY), keychain_badge());
    assert_eq!(tab.text(item_key(HostItem::Token)), "Replace token…");
    assert_eq!(
        tab.focused(),
        Some(item_key(HostItem::Token).to_owned()),
        "the keys return to what opened it"
    );
    assert!(
        tab.rt.state.settings.integrations.field.text.is_empty(),
        "the window keeps no token"
    );
}

#[test]
fn a_token_its_host_refuses_says_why_and_typing_over_it_asks_again() {
    let mut tab = Tab::reading(vec![host("github.com")]);
    tab.open("github.com", HostItem::Token);
    tab.type_in("ghp_bad");
    tab.press(SUBMIT_KEY);
    let asks = tab.asks();
    let [ForgeAsk::CheckToken { check, .. }] = asks.as_slice() else {
        panic!("the token is checked: {asks:?}");
    };
    tab.answer(ForgeAnswer::TokenChecked {
        host: "github.com".to_owned(),
        check: *check,
        result: Err(failure(ForgeErrorKind::Unauthenticated)),
    });
    assert_eq!(
        tab.text(SAID_KEY),
        "github.com didn't accept this token — check it was copied whole and hasn't expired"
    );
    assert_eq!(tab.text(SUBMIT_KEY), "Check token", "it can't be saved");

    tab.press(FIELD_KEY);
    tab.type_in("2");
    assert!(!tab.shows(SAID_KEY), "nothing is known of this one");
    tab.press(SUBMIT_KEY);
    assert!(matches!(
        tab.asks().as_slice(),
        [ForgeAsk::CheckToken { token, .. }] if *token == TokenText::new("ghp_bad2")
    ));
}

#[test]
fn a_saved_token_names_its_store_and_goes_once_confirmed() {
    for (tier, badge) in [
        (ForgeStorageTier::Keychain, keychain_badge().as_str()),
        (
            ForgeStorageTier::PrivateFile,
            "Settings token (Private file)",
        ),
    ] {
        let mut tab = Tab::reading(vec![saved(host("github.com"), "octocat", tier)]);
        tab.open("github.com", HostItem::Token);
        assert_eq!(tab.text(SAVED_TOKEN_TIER_KEY), badge);

        // Asked once, and taken back by "Cancel" and by Escape alike, the subview staying.
        tab.press(REMOVE_TOKEN_KEY);
        assert!(
            tab.text(REMOVE_TOKEN_QUESTION_KEY)
                .starts_with("Remove the token saved for github.com?")
        );
        assert_eq!(tab.focused(), Some(REMOVE_TOKEN_CONFIRM_KEY.to_owned()));
        tab.press(REMOVE_TOKEN_CANCEL_KEY);
        assert!(!tab.shows(REMOVE_TOKEN_QUESTION_KEY));
        tab.press(REMOVE_TOKEN_KEY);
        tab.key(Key::Escape);
        assert!(!tab.shows(REMOVE_TOKEN_QUESTION_KEY));
        assert!(tab.shows(SUBVIEW_KEY));
        assert_eq!(tab.asks(), []);

        tab.press(REMOVE_TOKEN_KEY);
        tab.press(REMOVE_TOKEN_CONFIRM_KEY);
        assert_eq!(
            tab.asks(),
            [ForgeAsk::RemoveToken {
                host: "github.com".to_owned()
            }],
            "confirmed once"
        );
        tab.answer(ForgeAnswer::Removed {
            host: "github.com".to_owned(),
            removal: Removal::Token,
            result: Ok(()),
        });
        assert!(!tab.shows(SUBVIEW_KEY));
        assert_eq!(
            tab.text(NOTICE_KEY),
            "Removed the saved token for github.com"
        );
        assert_eq!(
            tab.asks(),
            [ForgeAsk::Administration],
            "what it falls back to is read"
        );
    }
}

/// A token typed goes as the reader leaves by any way: stepping back, or shutting the sheet altogether.
#[test]
fn a_token_typed_goes_as_the_reader_leaves() {
    let mut tab = Tab::reading(vec![host("github.com")]);
    let holds_none = |tab: &Tab| {
        tab.rt.state.settings.integrations.field.text.is_empty()
            && tab.rt.state.model.integrations().sheet().is_none()
    };
    for leave in [
        (|tab: &mut Tab| tab.key(Key::Escape)) as fn(&mut Tab),
        |tab| tab.press(SETTINGS_BACK_KEY),
        |tab| tab.press(CANCEL_KEY),
    ] {
        tab.open("github.com", HostItem::Token);
        tab.type_in("ghp_secret");
        assert!(!holds_none(&tab));
        leave(&mut tab);
        assert!(holds_none(&tab));
        assert!(tab.shows(DETAIL_KEY), "a step back, not out");
        assert_eq!(tab.focused(), Some(item_key(HostItem::Token).to_owned()));
    }
    tab.open("github.com", HostItem::Token);
    tab.type_in("ghp_secret");
    tab.press(SETTINGS_CLOSE_KEY);
    assert!(!tab.shows(SETTINGS_SHEET_KEY));
    assert!(holds_none(&tab));
    assert_eq!(tab.asks(), []);
}

/// Where the run ends, nothing it was asked will be answered: the next finds the tab with nothing under way.
#[test]
fn a_run_that_ended_leaves_the_tab_to_be_read_afresh() {
    let mut tab = Tab::opening();
    tab.rt.update(|window, _| window.end_run());
    tab.settle();
    let mut replies = running(&mut tab.rt);
    asked(&mut replies);
    tab.replies = replies;
    tab.rt
        .update(|window, tx| window.open_integrations_settings(tx));
    tab.settle();
    assert_eq!(tab.asks(), [ForgeAsk::Administration]);
}

// ---- A host to add, and one to remove ----

#[test]
fn a_host_is_judged_as_it_is_typed_added_and_selected() {
    let mut tab = Tab::reading(vec![host("github.com")]);
    tab.press(ADD_HOST_KEY);
    assert_eq!(tab.text(SETTINGS_TITLE_KEY), "Add GitHub host");
    assert!(!tab.shows(SETTINGS_WITHIN_KEY), "it is of no host yet");

    tab.type_in("github.com");
    assert_eq!(tab.text(SAID_KEY), "github.com is already listed");
    tab.key(Key::Escape);
    assert_eq!(tab.focused(), Some(ADD_HOST_KEY.to_owned()));
    assert_eq!(tab.text(TITLE_KEY), "github.com", "the host stays selected");

    tab.press(ADD_HOST_KEY);
    tab.type_in("ghe.example.com");
    assert!(!tab.shows(SAID_KEY));
    tab.key(Key::Enter);
    assert_eq!(
        tab.asks(),
        [ForgeAsk::PutHost {
            host: "ghe.example.com".to_owned(),
            config: ForgeHostConfig::default(),
        }]
    );
    assert_eq!(tab.text(SUBMIT_KEY), "Adding…");
    tab.answer_host(
        HostAct::Put,
        Ok(custom("ghe.example.com")),
        "ghe.example.com",
    );
    assert_eq!(tab.listed(), ["github.com", "ghe.example.com"]);
    assert_eq!(tab.text(TITLE_KEY), "ghe.example.com");
    assert_eq!(tab.text(NOTICE_KEY), "Added ghe.example.com");
    assert_eq!(tab.focused(), Some(row_key("ghe.example.com")));
}

/// A host added by hand is removed once the reader has confirmed it twice; one Shaman finds for itself is never
/// offered for removal.
#[test]
fn a_host_added_by_hand_goes_once_confirmed_twice() {
    let mut tab = Tab::reading(vec![
        host("github.com"),
        host("acme.ghe.com"),
        custom("ghe.example.com"),
    ]);
    let remove = item_key(HostItem::RemoveHost);
    for found in ["github.com", "acme.ghe.com"] {
        tab.press(&row_key(found));
        assert!(!tab.shows(remove), "{found}");
    }
    tab.press(&row_key("ghe.example.com"));
    assert_eq!(tab.text(remove), "Remove host…");

    tab.press(remove);
    assert!(
        tab.text(REMOVAL_QUESTION_KEY)
            .starts_with("Remove ghe.example.com?")
    );
    tab.press(REMOVAL_CONFIRM_KEY);
    assert!(
        tab.text(REMOVAL_QUESTION_KEY)
            .contains("forgets ghe.example.com's settings and its saved token"),
        "the second question says what goes with it"
    );
    assert_eq!(tab.asks(), [], "asked twice");
    tab.press(REMOVAL_CANCEL_KEY);
    assert!(!tab.shows(REMOVAL_KEY));
    assert_eq!(tab.focused(), Some(remove.to_owned()));

    // Taken back, it begins again; so it does where the reader turned to another host, or pressed Escape.
    tab.press(remove);
    tab.press(REMOVAL_CONFIRM_KEY);
    tab.press(&row_key("github.com"));
    tab.press(&row_key("ghe.example.com"));
    assert!(!tab.shows(REMOVAL_KEY));
    tab.press(remove);
    tab.key(Key::Escape);
    assert!(!tab.shows(REMOVAL_KEY));
    assert!(tab.shows(SETTINGS_SHEET_KEY), "the sheet stays");

    // By the keyboard alone, what confirms it holding the keys through both questions.
    tab.press(remove);
    assert_eq!(tab.focused(), Some(REMOVAL_CONFIRM_KEY.to_owned()));
    tab.type_in(" ");
    tab.type_in(" ");
    assert_eq!(
        tab.asks(),
        [ForgeAsk::RemoveHost {
            host: "ghe.example.com".to_owned()
        }]
    );
    assert_eq!(tab.text(remove), "Removing…");
    tab.answer(ForgeAnswer::Removed {
        host: "ghe.example.com".to_owned(),
        removal: Removal::Host,
        result: Ok(()),
    });
    assert_eq!(tab.listed(), ["github.com", "acme.ghe.com"]);
    assert_eq!(tab.text(NOTICE_KEY), "Removed ghe.example.com");
    assert_eq!(tab.focused(), Some(row_key("github.com")));
}

// ---- The account and the aliases ----

#[test]
fn the_preferred_gh_user_is_edited_in_its_subview_and_cleared_by_emptying_it() {
    let mut named = host("github.com");
    named.config.preferred_user = Some("octo".to_owned());
    let mut tab = Tab::reading(vec![named]);
    assert_eq!(tab.text(&value_key(HostItem::PreferredUser)), "octo");
    tab.open("github.com", HostItem::PreferredUser);
    assert_eq!(tab.text(SETTINGS_TITLE_KEY), "Preferred gh user");
    tab.type_in("cat");
    tab.key(Key::Enter);
    let user = |user: Option<&str>| {
        [ForgeAsk::PutHost {
            host: "github.com".to_owned(),
            config: ForgeHostConfig {
                preferred_user: user.map(str::to_owned),
                ..ForgeHostConfig::default()
            },
        }]
    };
    assert_eq!(tab.asks(), user(Some("octocat")));
    let mut named = host("github.com");
    named.config.preferred_user = Some("octocat".to_owned());
    tab.answer_host(HostAct::Put, Ok(named), "github.com");
    assert_eq!(tab.text(&value_key(HostItem::PreferredUser)), "octocat");

    tab.open("github.com", HostItem::PreferredUser);
    for _ in 0.."octocat".len() {
        tab.key(Key::Backspace);
    }
    tab.press(SUBMIT_KEY);
    assert_eq!(tab.asks(), user(None));
    tab.answer_host(
        HostAct::Put,
        Err(ForgeFailure::new(None, "the file can't be written")),
        "github.com",
    );
    assert_eq!(
        tab.text(SAID_KEY),
        "Couldn't save: the file can't be written",
        "a save refused keeps its subview"
    );
}

#[test]
fn ssh_aliases_are_added_judged_removed_and_saved_together() {
    let mut named = custom("ghe.example.com");
    named.config.ssh_aliases = vec!["ghe".to_owned(), "github-old".to_owned()];
    let mut tab = Tab::reading(vec![host("github.com"), named.clone()]);
    tab.press(&row_key("ghe.example.com"));
    assert_eq!(
        tab.text(&value_key(HostItem::SshAliases)),
        "ghe, github-old"
    );
    tab.open("ghe.example.com", HostItem::SshAliases);
    assert_eq!(tab.text(SETTINGS_WITHIN_KEY), "ghe.example.com");
    assert_eq!(tab.text(SETTINGS_TITLE_KEY), "SSH aliases");

    // One that is no alias is refused as it is added, kept in the field to be put right.
    tab.type_in("git@work");
    tab.press(ADD_ALIAS_KEY);
    assert!(tab.text(SAID_KEY).contains("isn't an SSH alias"));
    assert!(!tab.shows(&alias_key(2)));
    for _ in 0.."git@work".len() {
        tab.key(Key::Backspace);
    }
    assert!(!tab.shows(SAID_KEY));

    tab.type_in("GitHub-Work");
    tab.key(Key::Enter);
    assert_eq!(
        element(&tab.rt, &alias_key(2)).label.as_deref(),
        Some("github-work"),
        "as the server keeps it"
    );
    tab.type_in("ghe");
    tab.key(Key::Enter);
    assert!(!tab.shows(&alias_key(3)), "it is there already");

    tab.press(&remove_alias_key(1));
    assert_eq!(
        element(&tab.rt, &alias_key(1)).label.as_deref(),
        Some("github-work")
    );
    assert_eq!(tab.asks(), [], "nothing is saved until the reader says");

    // One typed and not added is saved with the rest.
    tab.press(FIELD_KEY);
    tab.type_in("enterprise");
    tab.press(SUBMIT_KEY);
    named.config.ssh_aliases = vec![
        "ghe".to_owned(),
        "github-work".to_owned(),
        "enterprise".to_owned(),
    ];
    assert_eq!(
        tab.asks(),
        [ForgeAsk::PutHost {
            host: "ghe.example.com".to_owned(),
            config: named.config.clone(),
        }]
    );
    tab.answer_host(HostAct::Put, Ok(named), "ghe.example.com");
    assert!(!tab.shows(SUBVIEW_KEY));
    assert_eq!(
        tab.text(&value_key(HostItem::SshAliases)),
        "ghe, github-work, enterprise"
    );
}

/// An alias is spelled as it is, one that reads as a word of the tab's own among them.
#[test]
fn an_alias_named_none_is_not_taken_for_there_being_none() {
    let value = value_key(HostItem::SshAliases);
    let mut named = host("github.com");
    let tab = Tab::reading(vec![named.clone()]);
    assert_eq!(tab.text(&value), "None");
    named.config.ssh_aliases = vec!["none".to_owned()];
    let tab = Tab::reading(vec![named]);
    assert_eq!(tab.text(&value), "none");
}

// ---- Words ----

/// What the tab says is sentence case, names GitHub plainly, and capitalises no term of Shaman's own.
#[test]
fn every_word_of_the_tab_is_plain_sentence_case() {
    let mut texts = Vec::new();
    for scene in [
        "settings-integrations",
        "settings-integrations-token",
        "settings-integrations-narrow",
    ] {
        let mut rt = Opening::new().open().rt;
        crate::testing::pose(&mut rt, scene);
        texts.extend(
            within(&rt, SETTINGS_SHEET_KEY)
                .into_iter()
                .filter_map(|element| element.text),
        );
    }
    assert!(texts.iter().any(|text| text == "GitHub hosts"));
    for term in [
        "Forge Host",
        "Forge Identity",
        "Remote ",
        "Server ",
        "Personal Access Token",
        "Github",
        "Re-Check",
    ] {
        for text in texts.iter().filter(|text| text.as_str() != "Remote access") {
            assert!(!text.contains(term), "{text:?} says {term:?}");
        }
    }
}

/// The badge of a token kept in this machine's own credential store.
fn keychain_badge() -> String {
    format!(
        "Settings token ({})",
        shaman_client_model::integrations::CREDENTIAL_STORE
    )
}
