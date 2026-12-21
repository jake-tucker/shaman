//! Two independent windows. Only fixture setup and read-only assertions use the server directly.
use super::*;
use shaman_client_model::commands::SemanticCommandId as Id;

fn key(window: &mut Served, key: Key) {
    window.rt.key(KeyEvent {
        key,
        mods: Mods::default(),
    });
    window.pump();
}

fn command(window: &mut Served, command: Id) {
    window
        .rt
        .update(move |w, tx| assert!(w.run_command(command, tx)));
    window.pump();
}

fn tab_to(window: &mut Served, id: &str) {
    window.until(id, |rt| find(rt, id));

    for _ in 0..window.rt.elements().len() {
        let focus = window
            .rt
            .elements()
            .into_iter()
            .find(|e| e.focused)
            .and_then(|e| e.key);
        if focus.as_deref() == Some(id)
            || crate::testing::within(&window.rt, id)
                .iter()
                .any(|e| e.focused)
        {
            return;
        }
        key(window, Key::Tab);
    }
    panic!("Tab did not reach {id}");
}

fn button(window: &mut Served, id: &str, label: &str) {
    let control = window.until(id, |rt| find(rt, id));
    assert_eq!(control.role, "button", "{id}");
    assert_eq!(control.label.as_deref(), Some(label), "{id}");
    tab_to(window, id);
    key(window, Key::Enter);
}

fn open(tokio: &tokio::runtime::Runtime, server: &TestServer) -> (Served, tempfile::TempDir) {
    use shaman_protocol::SettingMutation;
    // Use an ephemeral port and advertise only localhost. Serving itself is still off.
    for setting in [
        SettingMutation::ServingPort { value: Some(0) },
        SettingMutation::ServingBindAddress {
            value: Some(std::net::Ipv4Addr::UNSPECIFIED.into()),
        },
    ] {
        tokio.block_on(server.user.mutate_setting(setting)).unwrap();
    }
    let holder = tempfile::tempdir().unwrap();
    let session = tokio.block_on(server.begin(&workspace(&holder), "Ordinary pairing"));
    let mut window = Served::on(server);
    window.rt.use_clipboard(&rune::clipboard::memory());
    let row = crate::sessions::key_of(&SessionReference::new(Default::default(), session));
    window.until("listed session", |rt| find(rt, &row));
    press(&mut window.rt, &row);
    window.until("open session", |rt| {
        rt.state.model.open().snapshot().map(|_| ())
    });
    press(&mut window.rt, "composer");
    key(&mut window, Key::Text("unsent draft".into()));
    window.rt.update(|w, _| w.composer.set_selection(7, 12));
    window.pump();
    assert_eq!(window.rt.state.composer.selected(), "draft");
    (window, holder)
}

fn identity(window: &mut Served) {
    let next = window.until("identity choice or ready", |rt| {
        if find(rt, "identity-setup").is_none() {
            return Some(None);
        }
        find(rt, "identity-setup-accept")
            .and_then(|e| e.label)
            .map(Some)
    });
    if let Some(label) = next {
        assert!(
            matches!(label.as_str(), "Use software alone" | "Use hybrid"),
            "{label}"
        );
        button(window, "identity-setup-accept", &label);
    }
}

fn issue(window: &mut Served, server: &TestServer, preset: PeerGrantPreset) -> String {
    window.pump();
    if !window.rt.state.model.settings().serving.enabled {
        window.until("administration snapshot", |rt| {
            (rt.state.model.access_reading().ready
                && !rt.state.model.serving_review().instance.is_nil()
                && rt.state.model.settings().serving.port == 0)
                .then_some(())
        });
        command(window, Id::ServeOpen);
        let switch = crate::settings::row_switch_key("serving.enabled");
        window.until("serving switch", |rt| find(rt, &switch));
        // A first identity arriving during review invalidates the snapshot. Confirm the updated review separately.
        for _ in 0..2 {
            tab_to(window, &crate::settings::row_key("serving.enabled"));
            key(window, Key::Text(" ".into()));
            window.until("activation review", |rt| find(rt, "identity-setup-accept"));
            assert!(server.server.serving_address().is_none());
            button(window, "identity-setup-accept", "Turn on serving");
            identity(window);
            let active = window.until("serving or updated review", |rt| {
                if rt.state.model.access_reading().running == Some(true)
                    && find(rt, "identity-setup").is_none()
                {
                    return Some(true);
                }
                (find(rt, "identity-setup").is_none()
                    && rt.elements().iter().any(|e| {
                        e.text
                            .as_deref()
                            .is_some_and(|s| s.contains("Review serving again"))
                    }))
                .then_some(false)
            });
            if active {
                break;
            }
        }
        assert!(window.rt.state.model.settings().serving.enabled);
    }
    command(window, Id::InviteComputer);
    if window.rt.state.model.invite_choices().unwrap().network {
        tab_to(window, "invite-network");
        key(window, Key::Enter);
    }
    tab_to(window, "invite-address");
    key(
        window,
        Key::Text(format!(
            "localhost:{}",
            server.server.serving_address().unwrap().port()
        )),
    );
    button(window, "invite-address-save", "Add address");
    if let Some(error) = find(&window.rt, "invite-address-error") {
        panic!("address refused {:?}", error.label);
    }
    button(window, "invite-access", "Edit permissions");
    let presets = "invite-presets-control";
    assert_eq!(find(&window.rt, presets).unwrap().role, "radiogroup");
    tab_to(window, presets);
    for _ in shaman_client_model::paired_peers::GrantChoice::ALL {
        if crate::testing::within(&window.rt, presets)
            .iter()
            .any(|e| e.focused && e.label.as_deref() == Some(preset.label()))
        {
            break;
        }
        key(window, Key::Right);
    }
    key(window, Key::Text(" ".into()));
    assert_eq!(
        window.rt.state.model.issuance().grant.grant(),
        preset.grant()
    );
    if find(&window.rt, "invite-create").is_none() {
        panic!(
            "review problem {:?}",
            find(&window.rt, "invite-way-note-problem").and_then(|e| e.label)
        );
    }
    button(window, "invite-create", "Create invite");
    button(window, "invite-copy", "Copy invite");
    let copied = window
        .recorded
        .copied
        .borrow_mut()
        .pop()
        .expect("copied invite");
    key(window, Key::Escape);
    assert!(!window.rt.state.settings.is_open());
    copied
}

fn redeem(window: &mut Served, invite: String, again: bool, reverse: bool) {
    let route = window.rt.state.model.open().route().cloned().unwrap();
    if !again {
        command(window, Id::PairOpen);
    }
    window.until("private field", |rt| {
        find(rt, "invite-retry").filter(|e| e.focused)
    });
    window.rt.paste(invite);
    const CONFIRM: &str = "invite-connect.confirm-0";
    button(window, CONFIRM, "Verify machine");
    identity(window);
    if window.until("verification answer", |rt| {
        if let Some(error) = rt.state.model.verification_error() {
            assert_eq!(error, shaman_client_model::invite::REVIEW_CHANGED);
            return Some(true);
        }
        find(rt, "invite-access-3").map(|_| false)
    }) {
        button(window, CONFIRM, "Try again");
        window.until("verified terms", |rt| {
            assert!(
                rt.state.model.verification_error().is_none(),
                "{:?}",
                rt.state.model.verification_error()
            );
            find(rt, "invite-access-3")
        });
    }
    key(window, Key::Escape);
    window.until("offline review retained", |rt| find(rt, "invite-pin"));
    button(window, CONFIRM, "Verify machine");
    window.until("verified again", |rt| find(rt, "invite-access-3"));
    button(window, CONFIRM, if again { "Pair again" } else { "Pair" });
    identity(window);
    window.until("confirmed", |rt| find(rt, "invite-result"));
    assert!(find(&window.rt, "invite-connect.pair-back.act-0").is_none());
    assert_eq!(
        find(&window.rt, "invite-result-detail-0")
            .is_some_and(|e| e.label.is_some_and(|l| l.contains("/serve"))),
        !reverse
    );
    assert_eq!(
        window.rt.state.model.outlook(),
        &shaman_protocol::Outlook::Local
    );
    if again {
        let name = window.rt.state.model.paired_remote().unwrap().name.clone();
        window.until("listed remote", |rt| {
            rt.state.model.remotes().named(&name).map(|_| ())
        });
        button(
            window,
            "invite-outlook.select-0",
            &format!("Look into {name}"),
        );
        assert_eq!(
            window.rt.state.model.outlook(),
            &shaman_protocol::Outlook::Remote(name)
        );
    } else {
        button(window, "invite-connect.close-0", "Done");
        window.until("composer focus restored", |rt| {
            find(rt, "composer").filter(|e| e.focused)
        });
        assert_eq!(window.rt.state.model.open().route(), Some(&route));
        assert_eq!(window.rt.state.composer.selected(), "draft");
        assert_eq!(window.rt.state.composer.text, "unsent draft");
    }
}

fn remove(window: &mut Served) {
    let peer = window.until("inbound peer", |rt| rt.state.model.peers().first().cloned());
    command(window, Id::PeersOpen);
    let remove = peers::part_key(&peer.id, "remove");
    button(window, &remove, &format!("Remove {}…", peer.name));
    window.until("cancel focused", |rt| {
        find(rt, removal::CANCEL_KEY).filter(|e| e.focused)
    });
    key(window, Key::Tab);
    assert!(find(&window.rt, removal::CONFIRM_KEY).unwrap().focused);
    key(window, Key::Enter);
    window.until("removed inbound", |rt| {
        rt.state.model.peers().is_empty().then_some(())
    });
    key(window, Key::Escape);
    window.pump();
}

#[test]
fn two_windows_pair_by_ordinary_invites_remove_independently_and_pair_again() {
    let tokio = runtime();
    let desk = tokio.block_on(TestServer::start("ordinary-desk"));
    let studio = tokio.block_on(TestServer::start("ordinary-studio"));
    let (mut first, _desk_holder) = open(&tokio, &desk);
    let (mut second, _studio_holder) = open(&tokio, &studio);
    let observe = PeerGrantPreset::Observe;
    let operate = PeerGrantPreset::Operate;
    let invite = issue(&mut second, &studio, observe);
    redeem(&mut first, invite, false, false);
    assert!(
        tokio
            .block_on(studio.user.list_offers())
            .unwrap()
            .held
            .is_empty()
    );
    let invite = issue(&mut first, &desk, operate);
    redeem(&mut second, invite, false, true);
    assert_eq!(
        peer_of(&tokio, &studio).grant.grant(),
        Some(observe.grant())
    );
    assert_eq!(peer_of(&tokio, &desk).grant.grant(), Some(operate.grant()));
    remove(&mut second);
    assert_eq!(peer_of(&tokio, &desk).grant.grant(), Some(operate.grant()));
    let invite = issue(&mut second, &studio, observe);
    first.until("reverse direction visible", |rt| {
        rt.state.model.peers().first().map(|_| ())
    });
    command(&mut first, Id::PeersOpen);
    let pin = peer_of(&tokio, &desk).fingerprint;
    let again = peers::part_key(&pin, "pair-again");
    tab_to(&mut first, &again);
    key(&mut first, Key::Enter);
    redeem(&mut first, invite, true, true);
    remove(&mut first);
    assert_eq!(
        peer_of(&tokio, &studio).grant.grant(),
        Some(observe.grant())
    );
    first.close();
    second.close();
}
