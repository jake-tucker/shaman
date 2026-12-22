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
        window.rt.state.model.landing_origin(),
        &shaman_protocol::Origin::Local
    );
    if again {
        let name = window.rt.state.model.paired_remote().unwrap().name.clone();
        window.until("listed remote", |rt| {
            rt.state.model.remotes().named(&name).map(|_| ())
        });
        button(
            window,
            "invite-landing.move-0",
            &format!("Look into {name}"),
        );
        assert_eq!(
            window.rt.state.model.landing_origin(),
            &shaman_protocol::Origin::Remote(name)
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

/// Both management endpoints and the relay are real. Only the person reading
/// the two screens and typing into the opposite client is simulated.
#[test]
fn interactive_terminal_to_desktop_uses_two_servers_and_waits_for_confirmation() {
    use crate::served::relays::DiscoveryRelay;
    use shaman::managed_client::ManagedEvent;
    use shaman::tui::{
        Application, ApplicationEvent as Event, ApplicationTransition as Transition, CommandId,
    };
    use shaman_protocol::{RelayMachinesAnswer, SettingMutation, interactive_pairing::*};
    fn invoke(app: &mut Application, id: Id) -> Transition {
        app.handle_event(Event::Command(CommandId::InvokeSemantic(id)))
            .unwrap()
    }
    let rt = runtime();
    let sender = rt.block_on(TestServer::start("code-sender"));
    let receiver = rt.block_on(TestServer::start("code-receiver"));
    let relay = rt.block_on(DiscoveryRelay::start());
    let address = &relay.address;
    rt.block_on(async {
        for server in [&sender, &receiver] {
            server
                .user
                .mutate_setting(SettingMutation::InteractivePairing { value: Some(true) })
                .await
                .unwrap();
            relay.login(&server.user).await;
        }
        sender.enable_serving().await;
        sender
            .user
            .set_relay_serve_through(address, true)
            .await
            .unwrap();
    });
    let mut app = Application::default();
    app.set_interactive_now_for_tests(Instant::now());
    let mut client = rt
        .block_on(ManagedClient::connect(sender.client_config()))
        .unwrap();
    let open_sender = async {
        while !app.client_model().access_reading().ready
            || !app.client_model().settings().interactive_pairing
            || app.client_model().access_reading().running != Some(true)
        {
            app.handle_event(Event::Managed(client.next().await.unwrap()))
                .unwrap();
        }
        app.handle_event(Event::Managed(ManagedEvent::Relays(
            client.list_relays().await.unwrap(),
        )))
        .unwrap();
        invoke(&mut app, Id::ServeOpen);
        let mut start = invoke(&mut app, Id::ServeIssueInvite);
        if start == Transition::Continue {
            start = invoke(&mut app, Id::ServeConfirm);
        }
        let Transition::BeginServing { request, .. } = start else {
            panic!("prepare invite")
        };
        let preparation = client.prepare_serving().await.unwrap();
        app.handle_event(Event::ServingPrepared {
            request,
            candidates: preparation.addresses,
            addresses_unavailable: None,
        })
        .unwrap();
        let Transition::IssueInvite { request, issuance } = invoke(&mut app, Id::ServeConfirm)
        else {
            panic!("issue invite")
        };
        let invite = client.issue_invite(issuance).await.unwrap();
        let pin = shaman_client_model::invite::decode(&invite.invite.0)
            .unwrap()
            .fingerprint;
        app.handle_event(Event::InviteIssued { request, invite })
            .unwrap();
        let Transition::OpenInteractiveDesktop(open) = invoke(&mut app, Id::ServeInteractivePair)
        else {
            panic!("start sending")
        };
        let owner_id = open.owner_id;
        let mut stream = client.open_interactive_desktop(open).await.unwrap();
        let state = stream.next().await.unwrap().unwrap();
        assert!(matches!(
            state,
            InteractiveDesktopState::AwaitingPeer { .. }
        ));
        app.handle_event(Event::InteractiveDesktopUpdated { owner_id, state })
            .unwrap();
        // Registration can follow the local serving answer.
        loop {
            let report = receiver.user.list_relay_machines(address).await.unwrap();
            if matches!(report.answer,RelayMachinesAnswer::Listed{machines,..} if machines.iter().any(|m|m.fingerprint==pin && m.waiting))
            {
                break;
            }
            tokio::task::yield_now().await;
        }
        (stream, owner_id, pin)
    };
    let (mut stream, owner_id, pin) = rt.block_on(async {
        tokio::time::timeout(PROGRESS_DEADLINE, open_sender)
            .await
            .expect("sender waiting at the relay")
    });
    let (mut window, _holder) = open(&rt, &receiver);
    command(&mut window, Id::PairOpen);
    let candidate = format!("candidate-select-{pin}");
    tab_to(&mut window, &candidate);
    key(&mut window, Key::Enter);
    let model = &window.rt.state.model;
    model.interactive_available().unwrap();
    assert_eq!(model.discovery.selected_fingerprint(), Some(pin.as_str()));
    assert_eq!(model.discovery.waiting_relays(&pin), [address.as_str()]);
    button(
        &mut window,
        &format!("interactive-receive-{address}"),
        &format!("Pair interactively via {address}"),
    );
    identity(&mut window);
    window.until("enter first code", |rt| {
        find(rt, "interactive-input").filter(|e| e.focused)
    });
    let first = rt.block_on(async {
        tokio::time::timeout(PROGRESS_DEADLINE, async {
            loop {
                let state = stream.next().await.unwrap().unwrap();
                let first = match &state {
                    InteractiveDesktopState::ShowingFirstCode { d_to_l_code, .. } => {
                        Some(d_to_l_code.as_str().to_owned())
                    }
                    InteractiveDesktopState::Closed { reason } => {
                        panic!("sender ended: {reason:?}")
                    }
                    _ => None,
                };
                app.handle_event(Event::InteractiveDesktopUpdated { owner_id, state })
                    .unwrap();
                if let Some(first) = first {
                    break first;
                }
            }
        })
        .await
        .unwrap()
    });
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 40)).unwrap();
    terminal.draw(|frame| app.render(frame)).unwrap();
    assert!(
        terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(|cell| cell.symbol())
            .collect::<String>()
            .contains(&first)
    );
    for c in first.chars() {
        key(&mut window, Key::Text(c.to_string()));
    }
    key(&mut window, Key::Enter);
    let second = window.until("recipient shows second code", |rt| {
        find(rt, "interactive-code").and_then(|e| e.text)
    });
    app.handle_event(Event::Command(CommandId::InsertServeInteractiveText(
        second,
    )))
    .unwrap();
    let Transition::SubmitInteractiveDesktopCode(request) =
        invoke(&mut app, Id::VerifyInteractiveCode)
    else {
        panic!("verify second code")
    };
    let answer = rt
        .block_on(client.submit_interactive_desktop_code(request))
        .unwrap();
    assert!(matches!(
        answer,
        InteractiveDesktopSubmitAnswer::Ok {
            outcome: InteractiveDesktopSubmitOutcome::Delivered
        }
    ));
    app.handle_event(Event::InteractiveDesktopCodeAnswered { owner_id, answer })
        .unwrap();
    drop(stream);
    let unpaired = || {
        assert!(rt.block_on(sender.user.list_peers()).unwrap().is_empty());
        assert!(
            rt.block_on(receiver.user.list_remotes())
                .unwrap()
                .is_empty()
        );
    };
    const CONFIRM: &str = "invite-connect.confirm-0";
    window.until("offline preview", |rt| {
        find(rt, CONFIRM).filter(|e| e.focused && e.label.as_deref() == Some("Verify machine"))
    });
    assert!(find(&window.rt, "invite-pin").is_some());
    unpaired();
    button(&mut window, CONFIRM, "Verify machine");
    identity(&mut window);
    window.until("verified access", |rt| {
        assert!(
            rt.state.model.verification_error().is_none(),
            "{:?}",
            rt.state.model.verification_error()
        );
        find(rt, "invite-access-3")
    });
    unpaired();
    button(&mut window, CONFIRM, "Pair");
    identity(&mut window);
    window.until("confirmed pairing", |rt| find(rt, "invite-result"));
    assert_eq!(rt.block_on(sender.user.list_peers()).unwrap().len(), 1);
    assert_eq!(rt.block_on(receiver.user.list_remotes()).unwrap().len(), 1);
    window.close();
    rt.block_on(relay.stop());
}
