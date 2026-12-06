use rune::{Key, KeyEvent, Runtime};
use shaman_client_runtime::Replies;
use shaman_managed_client::ProviderRefusalKind;
use shaman_protocol::{AcpLaunch, ProviderId};

use super::*;
use crate::fixtures;
use crate::run::Desktop;
use crate::run::own::{OwnAnswer, ProvidersAnswer};
use crate::settings::SETTINGS_TITLE_KEY;
use crate::settings::providers::tests::{
    BARE, attached, on_providers, press_in_detail, providers_requests, read_asked, select, settled,
};
use crate::settings::providers::{
    ADD_MANUAL_KEY, EDIT_KEY, NOTICE_KEY, ProvidersSubject, ProvidersSubview,
};
use crate::testing::{asked, element, find, hand_own, press, text_of};

/// The window's ask of a save, where it asked one.
fn saved(replies: &mut Replies<Desktop>) -> Option<(u64, ProviderId, ManualAcpProvider)> {
    match providers_requests(&asked(replies)).as_slice() {
        [] => None,
        [
            ProvidersRequest::DefineManual {
                request_id,
                provider,
                definition,
            },
        ] => Some((*request_id, provider.clone(), definition.clone())),
        other => panic!("only a save is asked: {other:?}"),
    }
}

fn form(rt: &Runtime<Window>) -> &ManualForm {
    rt.state
        .settings
        .providers
        .manual
        .as_ref()
        .expect("the form is open")
}

fn edit(rt: &mut Runtime<Window>, change: impl FnOnce(&mut ManualForm) + 'static) {
    rt.update(move |window, _| {
        change(
            window
                .settings
                .providers
                .manual
                .as_mut()
                .expect("the form is open"),
        );
        window.manual_form_edited();
    });
    settled(rt);
}

fn esc(rt: &mut Runtime<Window>) {
    rt.key(KeyEvent {
        key: Key::Escape,
        mods: BARE,
    });
    settled(rt);
}

#[test]
fn adding_one_drills_in_under_a_breadcrumb_and_esc_steps_back_dropping_the_draft() {
    let (mut rt, mut replies) = attached();
    on_providers(&mut rt, &mut replies);
    press(&mut rt, ADD_MANUAL_KEY);
    settled(&mut rt);

    assert_eq!(
        rt.state.settings.providers.subview,
        ProvidersSubview::ManualForm { editing: None }
    );
    assert_eq!(text_of(&rt, SETTINGS_TITLE_KEY), "Add manual ACP provider");
    assert_eq!(text_of(&rt, SAVE_KEY), "Add provider");
    assert!(
        find(&rt, ID_LOCK_KEY).is_none(),
        "a new definition's ID is the reader's to type"
    );
    let fields = element(&rt, FIELDS_KEY).rect;
    let sheet = element(&rt, crate::settings::SETTINGS_SHEET_KEY).rect;
    assert!(
        fields[2] <= FORM_MAX_WIDTH + 0.5,
        "the column is at most 620 pt: {fields:?}"
    );
    let centre = |r: [f32; 4]| r[0] + r[2] / 2.0;
    assert!(
        (centre(fields) - centre(sheet)).abs() < 1.0,
        "the column is centred"
    );
    assert!(
        element(&rt, SCROLL_KEY).rect[3] > 0.0,
        "its scroll viewport has a height of its own"
    );

    edit(&mut rt, |form| form.id = TextEdit::new("draft"));
    esc(&mut rt);
    assert_eq!(
        rt.state.settings.providers.subview,
        ProvidersSubview::Detail
    );
    assert!(
        rt.state.settings.providers.manual.is_none(),
        "the draft goes with the form"
    );
    assert!(rt.state.settings.is_open());
}

#[test]
fn editing_locks_the_id_and_masks_every_value_until_it_is_revealed() {
    let (mut rt, mut replies) = attached();
    on_providers(&mut rt, &mut replies);
    select(&mut rt, "goose");
    press_in_detail(&mut rt, EDIT_KEY);
    settled(&mut rt);

    assert_eq!(text_of(&rt, SAVE_KEY), "Save changes");
    assert!(find(&rt, ID_LOCK_KEY).is_some());
    assert_eq!(form(&rt).command.text, "goose");
    assert_eq!(
        form(&rt)
            .args
            .iter()
            .map(|arg| arg.text.as_str())
            .collect::<Vec<_>>(),
        ["acp"]
    );
    let reveal_label =
        |rt: &Runtime<Window>, row: usize| element(rt, &reveal_key(row)).label.unwrap_or_default();
    let secret_row = form(&rt)
        .env
        .iter()
        .position(|row| row.name.text == "OPENAI_API_KEY")
        .expect("the key is a row");
    assert!(
        form(&rt)
            .env
            .iter()
            .all(|row| row.value.is_secure() && !row.revealed),
        "every value is held secure and drawn masked"
    );
    assert_eq!(
        reveal_label(&rt, secret_row),
        format!("Reveal value {}", secret_row + 1)
    );

    press(&mut rt, &reveal_key(secret_row));
    settled(&mut rt);
    assert!(form(&rt).env[secret_row].revealed);
    assert_eq!(
        reveal_label(&rt, secret_row),
        format!("Hide value {}", secret_row + 1)
    );
    assert!(
        !form(&rt).env[1 - secret_row].revealed,
        "the other stays masked"
    );

    press(&mut rt, REVEAL_ALL_KEY);
    settled(&mut rt);
    assert!(form(&rt).env.iter().all(|row| row.revealed));
    assert_eq!(text_of(&rt, REVEAL_ALL_KEY), "Hide all");
    rt.update(|window, tx| {
        assert!(window.run_settings_command(SemanticCommandId::ManualFormRevealToggle, tx));
    });
    settled(&mut rt);
    assert!(form(&rt).env.iter().all(|row| !row.revealed));
}

#[test]
fn the_forms_debug_names_its_variables_and_tells_no_value() {
    let definition = ManualAcpProvider {
        display_name: None,
        acp: AcpLaunch {
            command: "my-acp".to_owned(),
            args: Vec::new(),
            env: shaman_protocol::AcpEnv::from([("TOKEN", "hunter2")]),
        },
    };
    let mut form = ManualForm::editing(&ProviderId::new("my-acp"), &definition);
    form.env[0].revealed = true;
    let told = format!("{form:?}");
    assert!(told.contains("TOKEN"), "{told}");
    assert!(!told.contains("hunter2"), "{told}");
}

#[test]
fn a_draft_is_refused_beneath_the_field_at_fault_and_nothing_is_asked() {
    let (mut rt, mut replies) = attached();
    on_providers(&mut rt, &mut replies);
    press(&mut rt, ADD_MANUAL_KEY);
    settled(&mut rt);

    edit(&mut rt, |form| form.id = TextEdit::new("Not A Slug"));
    let id_error = element(&rt, &error_key(ManualField::Id, None));
    assert!(
        id_error
            .text
            .as_deref()
            .unwrap()
            .starts_with("Not a usable ID"),
        "said as it is typed"
    );
    let danger = crate::theme::styles(crate::theme::Theme::NEUTRAL, crate::theme::Form::Light)
        .kit
        .c
        .danger
        .fg;
    assert_eq!(id_error.text_color, Some(danger));

    edit(&mut rt, |form| {
        form.id = TextEdit::new("my-provider");
        form.command = TextEdit::new("./my-provider");
    });
    assert!(find(&rt, &error_key(ManualField::Id, None)).is_none());
    press(&mut rt, SAVE_KEY);
    settled(&mut rt);
    assert!(saved(&mut replies).is_none());
    let command_error = element(&rt, &error_key(ManualField::Command, None));
    assert!(
        command_error
            .text
            .as_deref()
            .unwrap()
            .contains("relative path")
    );
    assert_eq!(command_error.text_color, Some(danger));
    assert!(
        element(&rt, &error_key(ManualField::Command, None)).rect[1]
            > element(&rt, COMMAND_KEY).rect[1],
        "it stands beneath its field"
    );

    edit(&mut rt, |form| {
        form.command = TextEdit::new("my-provider");
        form.env = vec![VariableRow::new("", "orphan")];
    });
    assert!(
        find(&rt, &error_key(ManualField::Command, None)).is_none(),
        "an edit clears it"
    );
    press(&mut rt, SAVE_KEY);
    settled(&mut rt);
    assert!(saved(&mut replies).is_none());
    assert_eq!(
        text_of(&rt, &error_key(ManualField::Environment, Some(0))),
        "Name this variable"
    );

    edit(&mut rt, |form| form.id = TextEdit::new("goose"));
    edit(&mut rt, |form| form.env.clear());
    press(&mut rt, SAVE_KEY);
    settled(&mut rt);
    assert!(
        saved(&mut replies).is_none(),
        "goose is defined by hand already"
    );
    assert!(text_of(&rt, &error_key(ManualField::Id, None)).contains("Edit it from its details"));
}

#[test]
fn a_save_puts_the_definition_and_closes_on_the_provider_noting_what_drains() {
    let (mut rt, mut replies) = attached();
    on_providers(&mut rt, &mut replies);
    press(&mut rt, ADD_MANUAL_KEY);
    settled(&mut rt);
    edit(&mut rt, |form| {
        form.id = TextEdit::new("my-provider");
        form.display_name = TextEdit::new("My provider");
        form.command = TextEdit::new("my-provider");
        form.args = vec![TextEdit::new("--acp"), TextEdit::default()];
        form.env = vec![
            VariableRow::new("TOKEN", "secret"),
            VariableRow::new("", ""),
        ];
    });
    rt.update(|window, tx| {
        assert!(window.run_settings_command(SemanticCommandId::ManualFormSave, tx));
    });
    settled(&mut rt);
    let (request_id, provider, definition) = saved(&mut replies).expect("a save is asked");
    assert_eq!(provider.as_str(), "my-provider");
    assert_eq!(definition.display_name.as_deref(), Some("My provider"));
    assert_eq!(definition.acp.args, ["--acp"]);
    assert_eq!(
        definition.acp.env.variables().collect::<Vec<_>>(),
        [("TOKEN", "secret")]
    );
    assert_eq!(text_of(&rt, SAVE_KEY), "Saving…");

    let mut entry = fixtures::provider_inventory()
        .providers
        .into_iter()
        .find(|entry| entry.id.as_str() == "goose")
        .unwrap();
    entry.id = provider.clone();
    hand_own(
        &mut rt,
        OwnAnswer::Providers(ProvidersAnswer::ManualDefined {
            request_id,
            result: Ok(Box::new(ManualAcpProviderSaved {
                provider: entry,
                draining_sessions: 0,
            })),
        }),
    );
    settled(&mut rt);
    assert_eq!(
        rt.state.settings.providers.subview,
        ProvidersSubview::Detail
    );
    assert!(rt.state.settings.providers.manual.is_none());
    assert_eq!(rt.state.settings.providers.selected, Some(provider));
    assert_eq!(text_of(&rt, NOTICE_KEY), "Saved.");
    read_asked(&mut replies);
}

#[test]
fn what_the_server_refuses_stands_in_a_banner_over_the_form() {
    let (mut rt, mut replies) = attached();
    on_providers(&mut rt, &mut replies);
    select(&mut rt, "goose");
    press_in_detail(&mut rt, EDIT_KEY);
    settled(&mut rt);
    press(&mut rt, SAVE_KEY);
    let (request_id, provider, _) = saved(&mut replies).expect("a save is asked");
    assert_eq!(provider.as_str(), "goose");
    hand_own(
        &mut rt,
        OwnAnswer::Providers(ProvidersAnswer::ManualDefined {
            request_id,
            result: Err(ProviderFailure {
                kind: Some(ProviderRefusalKind::Conflict),
                message: "A session of goose is working; save once that has finished.".to_owned(),
            }),
        }),
    );
    settled(&mut rt);
    assert_eq!(
        text_of(&rt, BANNER_KEY),
        "Couldn't save it now. A session of goose is working; save once that has finished."
    );
    assert!(
        rt.state.settings.providers.manual.is_some(),
        "the draft stays to save again"
    );
    assert_eq!(text_of(&rt, SAVE_KEY), "Save changes");
}

#[test]
fn the_forms_scenes_draw_their_states() {
    use crate::testing::{Opening, pose};
    let mut rt = Opening::new().open().rt;
    pose(&mut rt, "settings-manual-form");
    assert!(find(&rt, &error_key(ManualField::Command, None)).is_some());
    pose(&mut rt, "settings-manual-form-edit");
    assert!(find(&rt, BANNER_KEY).is_some());
    assert!(find(&rt, ID_LOCK_KEY).is_some());
    pose(&mut rt, "settings-manual-form-narrow");
    assert!(
        element(&rt, NAME_KEY).rect[1] > element(&rt, ID_KEY).rect[1],
        "the display name stands beneath the ID"
    );
}

#[test]
fn every_way_out_of_the_form_drops_it_with_its_secrets() {
    let (mut rt, mut replies) = attached();
    on_providers(&mut rt, &mut replies);
    let open_with_a_secret = |rt: &mut Runtime<Window>| {
        press(rt, ADD_MANUAL_KEY);
        settled(rt);
        edit(rt, |form| {
            form.env = vec![VariableRow::new("TOKEN", "hunter2")]
        });
    };

    // Group cycling is suppressed inside the manual form so unsaved drafts and secrets are not accidentally dropped.
    open_with_a_secret(&mut rt);
    rt.update(|window, tx| {
        assert!(!window.run_settings_command(SemanticCommandId::SettingsTabPrevious, tx));
    });
    settled(&mut rt);
    assert_eq!(
        rt.state.settings.group,
        shaman_protocol::settings::SettingGroup::Providers
    );
    assert!(
        rt.state.settings.providers.manual.is_some(),
        "suppressed group cycling keeps the form open"
    );

    // Leaving via the breadcrumb drops the form and its secrets.
    rt.update(|window, tx| {
        assert!(window.run_settings_command(SemanticCommandId::SettingsProviderLeave, tx));
    });
    settled(&mut rt);
    assert!(
        rt.state.settings.providers.manual.is_none(),
        "leaving the subview drops it"
    );

    open_with_a_secret(&mut rt);
    rt.update(|window, tx| window.close_settings(tx));
    settled(&mut rt);
    assert!(
        rt.state.settings.providers.manual.is_none(),
        "shutting the sheet drops it"
    );

    on_providers(&mut rt, &mut replies);
    open_with_a_secret(&mut rt);
    edit(&mut rt, |form| {
        form.id = TextEdit::new("mine");
        form.command = TextEdit::new("mine");
    });
    press(&mut rt, SAVE_KEY);
    let (request_id, _, _) = saved(&mut replies).expect("a save is asked");
    esc(&mut rt);
    assert!(
        rt.state.settings.providers.manual.is_none(),
        "Esc drops it while it saves"
    );
    hand_own(
        &mut rt,
        OwnAnswer::Providers(ProvidersAnswer::ManualDefined {
            request_id,
            result: Err(ProviderFailure {
                kind: Some(ProviderRefusalKind::Conflict),
                message: "Busy.".to_owned(),
            }),
        }),
    );
    settled(&mut rt);
    assert!(
        rt.state.settings.providers.manual.is_none(),
        "an answer landing after the form went brings nothing back"
    );
    assert!(providers_requests(&asked(&mut replies)).is_empty());
}

#[test]
fn a_refusal_far_down_the_form_is_scrolled_into_view() {
    let (mut rt, mut replies) = attached();
    on_providers(&mut rt, &mut replies);
    press(&mut rt, ADD_MANUAL_KEY);
    settled(&mut rt);
    edit(&mut rt, |form| {
        form.id = TextEdit::new("mine");
        form.command = TextEdit::new("mine");
        form.args = (0..30)
            .map(|row| TextEdit::new(format!("--flag-{row}")))
            .collect();
        form.args[29] = TextEdit::new("broken\nline");
    });
    let viewport = element(&rt, SCROLL_KEY).rect;
    let key = error_key(ManualField::Arguments, Some(29));
    assert!(find(&rt, &key).is_none());

    press(&mut rt, SAVE_KEY);
    settled(&mut rt);
    assert!(saved(&mut replies).is_none());
    let error = element(&rt, &key).rect;
    assert!(
        error[1] >= viewport[1] && error[1] + error[3] <= viewport[1] + viewport[3] + 0.5,
        "the error stands within the viewport: {error:?} in {viewport:?}"
    );
}

#[test]
fn a_new_id_says_what_it_overrides_in_the_providers_own_words() {
    let (mut rt, mut replies) = attached();
    on_providers(&mut rt, &mut replies);
    press(&mut rt, ADD_MANUAL_KEY);
    settled(&mut rt);
    edit(&mut rt, |form| form.id = TextEdit::new("opencode"));
    assert_eq!(
        text_of(&rt, ID_HINT_KEY),
        "Overrides registry v1.4.2 while this definition stands."
    );
    edit(&mut rt, |form| form.id = TextEdit::new("gemini"));
    assert_eq!(
        text_of(&rt, ID_HINT_KEY),
        "Overrides detected binary while this definition stands."
    );
    edit(&mut rt, |form| form.id = TextEdit::new("fresh"));
    assert_eq!(
        text_of(&rt, ID_HINT_KEY),
        "Lowercase letters, digits, - and _."
    );
}

#[test]
fn rows_are_removed_and_revealed_through_the_forms_commands() {
    let (mut rt, mut replies) = attached();
    on_providers(&mut rt, &mut replies);
    press(&mut rt, ADD_MANUAL_KEY);
    settled(&mut rt);
    edit(&mut rt, |form| {
        form.args = vec![TextEdit::new("a"), TextEdit::new("b")];
        form.env = vec![VariableRow::new("ONE", "1"), VariableRow::new("TWO", "2")];
    });
    let run = |rt: &mut Runtime<Window>, command, subject| {
        rt.update(move |window, tx| {
            assert!(window.run_providers_command_on(command, subject, tx));
        });
        settled(rt);
    };
    run(
        &mut rt,
        SemanticCommandId::ManualFormRevealToggle,
        ProvidersSubject::Variable(1),
    );
    assert!(!form(&rt).env[0].revealed && form(&rt).env[1].revealed);
    run(
        &mut rt,
        SemanticCommandId::ManualFormRemoveRow,
        ProvidersSubject::Argument(0),
    );
    assert_eq!(
        form(&rt)
            .args
            .iter()
            .map(|arg| arg.text.as_str())
            .collect::<Vec<_>>(),
        ["b"]
    );
    press(&mut rt, &remove_variable_key(0));
    settled(&mut rt);
    assert_eq!(form(&rt).env.len(), 1);
    assert_eq!(form(&rt).env[0].name.text, "TWO");
    run(
        &mut rt,
        SemanticCommandId::ManualFormRemoveRow,
        ProvidersSubject::Variable(7),
    );
    assert_eq!(form(&rt).env.len(), 1, "a row that is gone removes nothing");
}
