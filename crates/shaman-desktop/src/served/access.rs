//! What a Peer may do, between two real Servers: "Paired machines" in the settings view of the Server that says it, and
//! the window of the machine it is said to.

use shaman_protocol::{
    Peer, PeerCapability, PeerGrant, PeerGrantPreset, PostureCeiling, StatedGrant,
    UpdatePeerRequest, settings::SettingGroup,
};

use super::*;
use crate::settings::peers::{self, removal};

/// The one Peer paired with `server`, as it holds it.
fn peer_of(tokio: &tokio::runtime::Runtime, server: &TestServer) -> Peer {
    tokio
        .block_on(server.user.list_peers())
        .expect("list the Peers")
        .pop()
        .expect("one Peer is paired")
}

/// What the machine `server` knows as "studio" lets it do, as `server` learns by asking it.
fn grant_read_by(tokio: &tokio::runtime::Runtime, server: &TestServer) -> Option<PeerGrant> {
    tokio
        .block_on(server.user.probe_remote("studio"))
        .expect("ask the Remote");
    tokio
        .block_on(server.user.list_remotes())
        .expect("list the Remotes")
        .into_iter()
        .find(|remote| remote.name == "studio")
        .and_then(|remote| {
            Some(PeerGrant::new(
                remote.capabilities?,
                remote.posture_ceiling?,
            ))
        })
}

fn says(grant: PeerGrant) -> UpdatePeerRequest {
    UpdatePeerRequest {
        grant: StatedGrant::from(grant),
        add_capabilities: Vec::new(),
        expected_revision: None,
        remove_capabilities: Vec::new(),
    }
}

#[test]
fn a_peer_is_listed_edited_and_removed_live_from_the_settings_view() {
    let tokio = runtime();
    let studio = tokio.block_on(TestServer::start("desktop-peers-studio"));
    let laptop = tokio.block_on(TestServer::start("desktop-peers-laptop"));
    let address = tokio.block_on(studio.enable_serving());

    let (mut served, _holder) = on_its_landing(&studio);
    press(&mut served.rt, crate::settings::GEAR_BUTTON_KEY);
    served.rt.update(|window, _| {
        window.settings.group = SettingGroup::RemoteAccess;
    });
    served.until("nobody is paired yet", |rt| find(rt, peers::EMPTY_KEY));

    // Paired while the view stands open, it is listed as it is told.
    tokio.block_on(laptop.pair_with("studio", &studio, address));
    let peer = peer_of(&tokio, &studio);
    let part = |part: &str| peers::part_key(&peer.id, part);
    served.until("the machine is listed", |rt| find(rt, &part("manage")));
    served
        .rt
        .update(|_, tx| tx.scroll_into_view_in(crate::settings::SETTINGS_LIST_KEY, part("manage")));
    for _ in 0..40 {
        served.pump();
    }
    press(&mut served.rt, &part("manage"));
    served.until("the Peer is listed", |rt| {
        find(rt, &part("access")).filter(|_| text_of(rt, &part("access")) == "Full")
    });
    assert_eq!(text_of(&served.rt, peers::COUNT_KEY), "1");
    assert_eq!(text_of(&served.rt, &part("name")), peer.name);
    let remove = part("remove");
    served.rt.update(move |_, tx| {
        tx.scroll_into_view_in(crate::settings::SETTINGS_LIST_KEY, remove);
    });
    for _ in 0..40 {
        served.pump();
    }

    // Hold a confirmed pause in transit while the desktop saves a different edit.
    use shaman::tui::{
        Application, ApplicationEvent, ApplicationTransition, CommandId,
        SemanticCommandId as Action,
    };
    use shaman_client_model::access::{PeerAnswer, PeerAsk};
    let mut stream = tokio
        .block_on(ManagedClient::connect(studio.client_config()))
        .unwrap();
    let mut terminal = Application::default();
    let mut follow = |app: &mut Application, revision| {
        tokio.block_on(async {
            tokio::time::timeout(PROGRESS_DEADLINE, async {
                while !app.client_model().access_reading().ready
                    || !app
                        .client_model()
                        .peers()
                        .iter()
                        .any(|p| p.grant_revision == revision)
                {
                    app.handle_event(ApplicationEvent::Managed(stream.next().await.unwrap()))
                        .unwrap();
                }
            })
            .await
            .unwrap();
        });
    };
    follow(&mut terminal, peer.grant_revision);
    let invoke = |app: &mut Application, action| {
        app.handle_event(ApplicationEvent::Command(CommandId::InvokeSemantic(action)))
            .unwrap()
    };
    for command in [
        Action::PeersOpen,
        Action::ServeEditPeer,
        // Full without network read appears as a custom set in the editor.
        if peer.grant.grant().unwrap().reads_network() {
            Action::ServeGrantNextChoice
        } else {
            Action::ServeGrantPreviousChoice
        },
        Action::ServeGrantSave,
        Action::ServeGrantNextChoice,
    ] {
        assert_eq!(
            invoke(&mut terminal, command),
            ApplicationTransition::Continue
        );
    }
    let ApplicationTransition::Peers(PeerAsk::Update {
        request_id,
        request,
        ..
    }) = invoke(&mut terminal, Action::ServeGrantSave)
    else {
        panic!("confirmed pause")
    };

    // Saved here, the edit is what the Server holds and what it tells that machine.
    press(&mut served.rt, &part("edit"));
    served.until("the editor opens", |rt| find(rt, peers::SAVE_KEY));
    press(
        &mut served.rt,
        &peers::capability_key(PeerCapability::UsageRead),
    );
    press(&mut served.rt, peers::SAVE_KEY);
    served.until("the edit is saved and told back", |rt| {
        (find(rt, peers::SAVE_KEY).is_none() && text_of(rt, &part("access")) != "Full")
            .then_some(())
    });
    let held = peer_of(&tokio, &studio)
        .grant
        .grant()
        .expect("a whole Grant");
    assert!(!held.allows(PeerCapability::UsageRead));
    assert!(held.operates());
    served.until("the Peer's own machine is told", |_| {
        (grant_read_by(&tokio, &laptop).as_ref() == Some(&held)).then_some(())
    });

    let stale = tokio
        .block_on(studio.user.update_peer(&peer.id, &request))
        .expect_err("stale pause");
    follow(&mut terminal, peer_of(&tokio, &studio).grant_revision);
    terminal
        .handle_event(ApplicationEvent::Peers(PeerAnswer::Updated {
            request_id,
            result: Err(stale.to_string()),
        }))
        .unwrap();
    assert_eq!(peer_of(&tokio, &studio).grant.grant().as_ref(), Some(&held));
    // Reviewing again must not submit the stale confirmation.
    assert_eq!(
        invoke(&mut terminal, Action::ServeGrantSave),
        ApplicationTransition::Continue
    );
    invoke(&mut terminal, Action::ServeGrantNextChoice);
    let ApplicationTransition::Peers(PeerAsk::Update { request, .. }) =
        invoke(&mut terminal, Action::ServeGrantSave)
    else {
        panic!("reviewed pause")
    };
    tokio
        .block_on(studio.user.update_peer(&peer.id, &request))
        .expect("pause after review");
    served.until("the Peer stands paused", |rt| {
        (text_of(rt, &part("access")) == "Paused").then_some(())
    });

    let paused = peer_of(&tokio, &studio);
    assert_eq!(paused.saved_grant.as_ref(), Some(&held));
    press(&mut served.rt, &part("edit"));
    served.until("saved access opens for review", |rt| {
        find(rt, peers::SAVE_KEY)
    });
    assert!(peer_of(&tokio, &studio).grant.grant().unwrap().is_paused());
    if held.reads_network() {
        press(&mut served.rt, peers::NETWORK_REVIEW_CONFIRM_KEY);
    }
    press(&mut served.rt, peers::SAVE_KEY);
    served.until("the peer resumes without pairing again", |rt| {
        (find(rt, peers::SAVE_KEY).is_none()
            && grant_read_by(&tokio, &laptop).as_ref() == Some(&held))
        .then_some(())
    });
    assert!(peer_of(&tokio, &studio).saved_grant.is_none());

    press(&mut served.rt, &part("remove"));
    served.until("the removal is asked about", |rt| {
        find(rt, removal::CONFIRM_KEY)
    });
    press(&mut served.rt, removal::CONFIRM_KEY);
    served.until("the Peer is gone from the view", |rt| {
        (find(rt, peers::EMPTY_KEY).is_some() && find(rt, removal::DIALOG_KEY).is_none())
            .then_some(())
    });
    assert!(
        tokio
            .block_on(studio.user.list_peers())
            .expect("list the Peers")
            .is_empty()
    );

    served.close();
    drop(laptop);
    drop(studio);
}

#[test]
fn a_window_follows_what_a_remote_lets_it_do_as_its_owner_changes_it() {
    let tokio = runtime();
    let local = tokio.block_on(TestServer::start("desktop-access-local"));
    let studio = tokio.block_on(TestServer::start("desktop-access-studio"));
    let address = tokio.block_on(studio.enable_serving());
    tokio.block_on(local.pair_with("studio", &studio, address));
    let holder = tempfile::tempdir().expect("workspace holder");
    let session = tokio.block_on(studio.begin(&workspace(&holder), "Begun on studio"));
    let peer = peer_of(&tokio, &studio);
    let grants = |grant: PeerGrant| {
        tokio
            .block_on(studio.user.update_peer(&peer.id, &says(grant)))
            .expect("change what the Peer may do");
    };

    let (mut served, _holder) = on_its_landing(&local);
    let remote = shaman::protocol::Outlook::Remote("studio".to_owned());
    let reference = SessionReference::new(remote.clone(), session);
    served.until("studio is listed", |rt| {
        rt.state.model.remotes().named("studio").map(|_| ())
    });
    served
        .rt
        .update(move |window, _| window.turn_outlook(remote));
    let row = crate::sessions::key_of(&reference);
    served.until("its Session is listed", |rt| find(rt, &row));
    press(&mut served.rt, &row);
    served.until("its Session opens", |rt| {
        rt.state.model.open().snapshot().and(find(rt, "composer"))
    });
    served.rt.update(|window, _| {
        window.composer.text = "Not sent yet".to_owned();
        window.composed();
    });

    grants(PeerGrantPreset::Observe.grant());
    served.until("the composer gives way to why", |rt| {
        find(rt, crate::restricted::BAR_KEY).filter(|_| find(rt, "composer").is_none())
    });
    assert!(text_of(&served.rt, crate::restricted::BAR_TEXT_KEY).starts_with("Read-only access"));
    assert!(served.rt.state.model.open().snapshot().is_some());

    let withheld = crate::sessions::withheld_key("studio");
    grants(PeerGrant::new([], PostureCeiling::Ask));
    served.until("its Sessions are withheld", |rt| find(rt, &withheld));
    assert!(find(&served.rt, &row).is_none());
    assert!(
        served.rt.state.model.open().snapshot().is_some(),
        "what was read stays"
    );

    grants(PeerGrantPreset::Full.grant());
    served.until("its Sessions are listed again", |rt| {
        find(rt, &row).and(find(rt, "composer"))
    });
    assert!(find(&served.rt, &withheld).is_none());
    assert!(find(&served.rt, crate::restricted::BAR_KEY).is_none());
    assert_eq!(served.rt.state.composer.text, "Not sent yet");
    // The Session is followed as it was: what happens there next is drawn here.
    tokio
        .block_on(studio.user.set_session_title(session, "Renamed on studio"))
        .expect("rename the Session on studio");
    served.until("the open Session is kept up to date again", |rt| {
        (text_of(rt, "band-title") == "Renamed on studio").then_some(())
    });

    served.close();
    drop(studio);
    drop(local);
}

#[test]
fn terminal_and_window_follow_the_same_access_across_replacement() {
    use futures_util::FutureExt;
    use shaman::tui::{Application, ApplicationEvent};
    use shaman_client_model::client::ClientModel;

    let tokio = runtime();
    let start = |channel| {
        tokio.block_on(TestServer::start_with_provider(
            (
                tempfile::tempdir().unwrap(),
                tempfile::tempdir().unwrap(),
                tempfile::tempdir().unwrap(),
            ),
            channel,
            Arc::new(Scripted::default()),
            true,
            |_, timings| {
                *timings = timings.clone().with_pair_back_offering_loopback();
                timings.shutdown_deadline = Duration::from_millis(300);
            },
            None,
        ))
    };
    let local = start("access-both");
    let studio = tokio.block_on(TestServer::start("access-other"));
    let address = tokio.block_on(studio.enable_serving());
    tokio.block_on(local.pair_with("studio", &studio, address));
    let mut stream = tokio
        .block_on(ManagedClient::connect(local.client_config()))
        .unwrap();
    let mut terminal = Application::default();
    let (mut window, _holder) = on_its_landing(&local);

    let mut converge = |server: &TestServer, expected: &[&str], populated: bool| {
        let run = server.server.descriptor().identity.instance_id;
        let current = |model: &ClientModel| {
            model
                .connection()
                .identity()
                .is_some_and(|identity| identity.instance_id == run)
                && model.access_reading().ready
                && model.peers().len() == usize::from(populated)
                && model.access_reading().offers.held.len() == usize::from(populated)
                && model.access_reading().offers.made.is_empty()
                && if populated {
                    model.access_reading().invite.state == shaman_protocol::InviteState::Standing
                        && model.access_reading().invite.serial > 0
                } else {
                    model.access_reading().invite.serial == 0
                }
                && model
                    .remotes()
                    .listed()
                    .iter()
                    .map(|remote| remote.name.as_str())
                    .eq(expected.iter().copied())
        };
        // Connections and last-seen times can change between the two stream
        // deliveries. Compare the relationships and access under test.
        let peer_access = |peer: &Peer| {
            (
                peer.id.clone(),
                peer.name.clone(),
                peer.fingerprint.clone(),
                peer.grant.clone(),
                peer.network_sharing.clone(),
            )
        };
        // Drain both streams on every pass. Reaching the expected names and
        // counts can precede the last grant or sharing update on either one.
        window.until("both clients receive the same access", |rt| {
            while let Some(event) = stream.next().now_or_never() {
                terminal
                    .handle_event(ApplicationEvent::Managed(
                        event.expect("terminal remains attached"),
                    ))
                    .unwrap();
            }
            let model = &rt.state.model;
            (current(model)
                && current(terminal.client_model())
                && model.remotes().listed() == terminal.client_model().remotes().listed()
                && model.peers().iter().map(peer_access).eq(terminal
                    .client_model()
                    .peers()
                    .iter()
                    .map(peer_access))
                && model.access_reading().offers == terminal.client_model().access_reading().offers
                && model.access_reading().invite == terminal.client_model().access_reading().invite)
                .then_some(())
        });
    };
    converge(&local, &["studio"], false);
    tokio
        .block_on(local.user.rename_remote("studio", "desk"))
        .unwrap();
    converge(&local, &["desk"], false);
    tokio.block_on(local.user.remove_remote("desk")).unwrap();
    converge(&local, &[], false);
    // Leave all four collections populated when the server disappears.
    let laptop = start("access-laptop");
    tokio.block_on(async {
        use shaman_protocol::{IssueInviteRequest, RedeemInviteRequest, Way};
        local.pair_with("studio", &studio, address).await;
        let here = local.enable_serving().await;
        laptop.enable_serving().await;
        let issue = || {
            local.user.issue_invite(
                IssueInviteRequest::offering(vec![Way::Direct(here)])
                    .granting(PeerGrantPreset::Full.grant()),
            )
        };
        let invite = issue().await.unwrap();
        laptop
            .user
            .redeem_invite(RedeemInviteRequest {
                invite: invite.invite,
                name: Some("office".into()),
                ways: vec![Way::Direct(here)],
                pair_back: true,
                network_sharing: None,
                network_sharing_reviewed: false,
                acked_serving_share: None,
                pair_back_grant: None,
                pair_back_network_sharing: None,
                pair_back_reviewed: false,
            })
            .await
            .unwrap();
        issue().await.unwrap();
    });
    converge(&local, &["studio"], true);
    let (state, root, _data, channel) = tokio.block_on(local.stop_for_replacement());
    let replacement = tokio.block_on(TestServer::start_in(
        state,
        root,
        tempfile::tempdir().unwrap(),
        channel,
    ));
    converge(&replacement, &[], false);
    window.close();
}

#[test]
fn terminal_and_window_trade_offline_remote_edits() {
    use shaman::tui::{Application, ApplicationEvent, CommandId, SemanticCommandId};
    let tokio = runtime();
    let local = tokio.block_on(TestServer::start("local-edits"));
    let studio = tokio.block_on(TestServer::start("offline-studio"));
    let address = tokio.block_on(studio.enable_serving());
    tokio.block_on(local.pair_with("studio", &studio, address));
    tokio.block_on(studio.stop_by_hand());
    let mut stream = tokio
        .block_on(ManagedClient::connect(local.client_config()))
        .unwrap();
    let mut terminal = Application::default();
    let (mut window, _holder) = on_its_landing(&local);
    let pin = window.until("remote listed", |rt| {
        let model = &rt.state.model;
        model
            .remotes()
            .named("studio")
            .filter(|_| model.access_reading().ready)
            .map(|r| r.fingerprint.clone())
    });
    press(&mut window.rt, crate::settings::GEAR_BUTTON_KEY);
    window
        .rt
        .update(|w, _| w.settings.group = SettingGroup::RemoteAccess);
    let manage = peers::part_key(&pin, "manage");
    let click = |window: &mut Served, key: &str| {
        window.until("control appears", |rt| find(rt, key));
        let target = key.to_owned();
        window.rt.update(move |_, tx| {
            tx.scroll_into_view_in(crate::settings::SETTINGS_LIST_KEY, target)
        });
        for _ in 0..40 {
            window.pump();
        }
        press(&mut window.rt, key);
    };
    click(&mut window, &manage);
    click(&mut window, &format!("remote-edit-{pin}-studio-open"));
    window.until("name focused", |rt| {
        rt.state.settings.remote_name.focused.then_some(())
    });
    for key in std::iter::once(Key::End)
        .chain("studio".chars().map(|_| Key::Backspace))
        .chain("desk".chars().map(|ch| Key::Text(ch.to_string())))
    {
        window.rt.key(KeyEvent {
            key,
            mods: Mods::default(),
        });
        window.pump();
    }
    assert_eq!(window.rt.state.settings.remote_name.text, "desk");
    click(&mut window, "remote-edit-save");
    window.until("saved and returned to the same machine", |rt| {
        find(rt, &manage).filter(|e| e.focused && rt.state.model.remotes().named("desk").is_some())
    });
    let mut follow = |terminal: &mut Application, name: &str| {
        tokio.block_on(async {
            tokio::time::timeout(PROGRESS_DEADLINE, async {
                while terminal.client_model().remotes().named(name).is_none()
                    || !terminal.client_model().access_reading().ready
                {
                    terminal
                        .handle_event(ApplicationEvent::Managed(stream.next().await.unwrap()))
                        .unwrap();
                }
            })
            .await
            .unwrap();
        });
    };
    follow(&mut terminal, "desk");
    let invoke =
        |app: &mut Application, cmd| app.handle_event(ApplicationEvent::Command(cmd)).unwrap();
    invoke(
        &mut terminal,
        CommandId::InvokeSemantic(SemanticCommandId::ConnectOpen),
    );
    terminal
        .handle_event(ApplicationEvent::RemotesListed(
            tokio.block_on(local.user.list_remotes()).unwrap(),
        ))
        .unwrap();
    invoke(
        &mut terminal,
        CommandId::InvokeSemantic(SemanticCommandId::ConnectNext),
    );
    invoke(
        &mut terminal,
        CommandId::InvokeSemantic(SemanticCommandId::ConnectEditRemote),
    );
    invoke(
        &mut terminal,
        CommandId::InvokeSemanticText(SemanticCommandId::RemoteEditInsert, " two".into()),
    );
    invoke(
        &mut terminal,
        CommandId::InvokeSemantic(SemanticCommandId::RemoteEditNextIcon),
    );
    invoke(
        &mut terminal,
        CommandId::InvokeSemantic(SemanticCommandId::RemoteEditSave),
    );
    let edit = terminal.take_remote_edit().unwrap();
    assert_eq!(edit.name, "desk two");
    let id = edit.id;
    let event = tokio.block_on(lose_apply_reply(&local, edit));
    let shaman_client_runtime::RuntimeEvent::RemoteEdit(answer) = event else {
        panic!("remote edit answer")
    };
    assert_eq!(answer, (id, Ok(())));
    terminal.finish_remote_edit(answer);
    assert!(!terminal.client_model().access_reading().editor.busy());
    assert!(
        terminal
            .client_model()
            .access_reading()
            .editor
            .draft()
            .is_none()
    );
    follow(&mut terminal, "desk two");
    window.until("terminal edit received", |rt| {
        rt.state
            .model
            .remotes()
            .named("desk two")
            .and_then(|r| r.icon.clone())
    });
    window.close();
}

/// Forward both requests to the real server, breaking the HTTP response body
/// only after the first commit. A second apply must fail this test even if the
/// server deduplicates it.
async fn lose_apply_reply(
    local: &TestServer,
    edit: shaman_protocol::RemoteEdit,
) -> shaman_client_runtime::RuntimeEvent {
    use axum::{
        Json, Router,
        body::{Body, Bytes},
        response::IntoResponse,
        routing::post,
    };
    use shaman_protocol::RemoteEditRequest;
    let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let mut descriptor = local.server.descriptor().clone();
    descriptor.base_url = format!("http://{}", listener.local_addr().unwrap());
    let (tx, mut seen) = tokio_mpsc::unbounded_channel();
    let real = local.user.administration();
    let router = Router::new().route(
        "/v1/pairing/remote-edit",
        post(move |Json(request): Json<RemoteEditRequest>| {
            let real = real.clone();
            let tx = tx.clone();
            async move {
                let apply = matches!(request, RemoteEditRequest::Apply(_));
                tx.send(request.clone()).unwrap();
                let receipt = real.remote_edit(request).await.unwrap();
                if apply {
                    let broken = futures_util::stream::once(async {
                        Err::<Bytes, _>(std::io::Error::other("lost edit reply"))
                    });
                    Body::from_stream(broken).into_response()
                } else {
                    Json(receipt).into_response()
                }
            }
        }),
    );
    let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let admin = shaman_managed_client::Administration::new(
        shaman::managed_client::loopback_http_client(),
        tokio::sync::watch::channel(descriptor).1,
    );
    let answer = tokio::time::timeout(
        PROGRESS_DEADLINE,
        shaman_client_runtime::access::edit_remote(&admin, edit.clone()),
    )
    .await
    .unwrap();
    task.abort();
    assert!(matches!(seen.try_recv(),Ok(RemoteEditRequest::Apply(actual)) if actual==edit));
    assert!(matches!(seen.try_recv(),Ok(RemoteEditRequest::Lookup(id)) if id==edit.id));
    assert!(seen.try_recv().is_err());
    answer
}

#[test]
fn attached_clients_review_pastes_independently_without_contacting_the_issuer() {
    use shaman::tui::{Application, ApplicationEvent, ApplicationTransition, CommandId};
    use shaman_client_model::invite::Review;
    let tokio = runtime();
    let local = tokio.block_on(TestServer::start("private-invite-review"));
    let mut stream = tokio
        .block_on(ManagedClient::connect(local.client_config()))
        .unwrap();
    let mut terminal = Application::default();
    let (mut window, _holder) = on_its_landing(&local);
    tokio.block_on(async {
        tokio::time::timeout(PROGRESS_DEADLINE, async {
            while !terminal.client_model().access_reading().ready {
                terminal
                    .handle_event(ApplicationEvent::Managed(stream.next().await.unwrap()))
                    .unwrap();
            }
        })
        .await
        .unwrap();
    });
    let memory = rune::clipboard::memory();
    window.rt.use_clipboard(&memory);
    press(&mut window.rt, "composer");
    // Direct loopback ways are filtered by the production policy. A loopback
    // HTTP relay is valid and remains in the dial plan on every platform.
    let listener = std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap();
    listener.set_nonblocking(true).unwrap();
    let relay = shaman_protocol::Way::Relay(format!("http://{}", listener.local_addr().unwrap()));
    let input = crate::invite::example_with_ways(vec![relay.clone()]);
    window.rt.paste(input.clone());
    window.until("private preview", |rt| find(rt, "invite-pin"));
    assert!(terminal.client_model().invite_review().is_none());
    let transition = terminal
        .handle_event(ApplicationEvent::Command(CommandId::PasteText(format!(
            "/pair {input}"
        ))))
        .unwrap();
    assert_eq!(transition, ApplicationTransition::Continue);
    window.pump();
    assert!(
        matches!(window.rt.state.model.invite_review(),Some(Review::Ready{preview,..}) if preview.fingerprint=="42".repeat(32))
    );
    assert!(
        matches!(terminal.client_model().invite_review(),Some(Review::Ready{preview,..}) if preview.ways==[relay])
    );
    assert_eq!(local.server.invite_requests(), 0);
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock,
        "no connections to the offered relay"
    );
    assert!(terminal.client_model().remotes().listed().is_empty());
    assert!(window.rt.state.model.remotes().listed().is_empty());
    window.close();
}

#[test]
fn serving_requires_confirmation_and_can_be_stopped_from_the_keyboard() {
    use shaman_protocol::SettingMutation;
    let tokio = runtime();
    let server = tokio.block_on(TestServer::start("desktop-serving-review"));
    tokio.block_on(async {
        server
            .user
            .mutate_setting(SettingMutation::ServingListener { value: Some(false) })
            .await
            .unwrap();
        server
            .user
            .administration()
            .ensure_identity(Default::default())
            .await
            .unwrap();
    });
    let (mut served, _holder) = on_its_landing(&server);
    served.until("identity and access snapshot", |rt| {
        (rt.state.model.access_reading().ready
            && rt.state.model.serving_review().fingerprint.is_some())
        .then_some(())
    });
    press(&mut served.rt, crate::settings::GEAR_BUTTON_KEY);
    served
        .rt
        .update(|w, _| w.settings.group = SettingGroup::RemoteAccess);
    let on = crate::settings::row_switch_key("serving.enabled");
    served.until("serving switch", |rt| find(rt, &on));
    press(&mut served.rt, &on);
    served.until("review before serving", |rt| {
        find(rt, "identity-setup-accept")
    });
    assert!(
        !tokio
            .block_on(server.user.serving_standing())
            .unwrap()
            .enabled
    );
    press(&mut served.rt, "identity-setup-accept");
    served.until("serving was saved and started", |rt| {
        (rt.state.model.settings().serving.enabled
            && rt.state.model.access_reading().running == Some(true)
            && find(rt, "identity-setup").is_none())
        .then_some(())
    });
    for key in [Key::Tab, Key::Enter] {
        served.rt.key(KeyEvent {
            key,
            mods: Mods::default(),
        });
        served.pump();
    }
    served.until("serving was stopped", |rt| {
        (!rt.state.model.settings().serving.enabled
            && rt.state.model.access_reading().running == Some(false))
        .then_some(())
    });
    assert!(
        !tokio
            .block_on(server.user.serving_standing())
            .unwrap()
            .enabled
    );
}

#[test]
fn two_windows_pair_by_ordinary_invites_remove_independently_and_pair_again() {
    use shaman_protocol::{IssueInviteRequest, Way};
    let tokio = runtime();
    let desk = tokio.block_on(TestServer::start("ordinary-desk"));
    let studio = tokio.block_on(TestServer::start("ordinary-studio"));
    let desk_way = Way::Direct(tokio.block_on(desk.enable_serving()));
    let studio_way = Way::Direct(tokio.block_on(studio.enable_serving()));
    let (mut first, _first_holder) = on_its_landing(&desk);
    let (mut second, _second_holder) = on_its_landing(&studio);
    let clipboard = rune::clipboard::memory();
    let pair = |window: &mut Served, issuer: &TestServer, way: Way, preset: PeerGrantPreset| {
        window.until("access ready", |rt| {
            rt.state.model.access_reading().ready.then_some(())
        });
        let invite = tokio
            .block_on(issuer.user.issue_invite(
                IssueInviteRequest::offering(vec![way]).granting(preset.unreviewed_grant()),
            ))
            .unwrap();
        window.rt.use_clipboard(&clipboard);
        press(&mut window.rt, "composer");
        window.rt.paste(invite.invite.0);
        window.until("offline preview", |rt| find(rt, "invite-connect.confirm-0"));
        press(&mut window.rt, "invite-connect.confirm-0");
        window.until("verified terms", |rt| find(rt, "invite-access-3"));
        assert!(tokio.block_on(issuer.user.list_peers()).unwrap().is_empty());
        press(&mut window.rt, "invite-connect.confirm-0");
        window.until("confirmed", |rt| find(rt, "invite-reverse-help"));
        let name = window.rt.state.model.paired_remote().unwrap().name.clone();
        press(&mut window.rt, "invite-connect.close-0");
        window.until("done", |rt| {
            rt.state.model.invite_review().is_none().then_some(())
        });
        assert_eq!(
            window.rt.state.model.outlook(),
            &shaman_protocol::Outlook::Local
        );
        assert_eq!(
            peer_of(&tokio, issuer).grant.grant(),
            Some(preset.unreviewed_grant())
        );
        assert!(
            tokio
                .block_on(issuer.user.list_offers())
                .unwrap()
                .held
                .is_empty()
        );
        name
    };
    let remote = pair(
        &mut first,
        &studio,
        studio_way.clone(),
        PeerGrantPreset::Observe,
    );
    pair(&mut second, &desk, desk_way, PeerGrantPreset::Full);
    let remove = |issuer: &TestServer| {
        tokio
            .block_on(issuer.user.remove_peer(&peer_of(&tokio, issuer).id))
            .unwrap();
        assert!(tokio.block_on(issuer.user.list_peers()).unwrap().is_empty());
    };
    remove(&studio);
    assert_eq!(
        peer_of(&tokio, &desk).grant.grant(),
        Some(PeerGrantPreset::Full.unreviewed_grant())
    );
    if tokio
        .block_on(desk.user.list_remotes())
        .unwrap()
        .iter()
        .any(|r| r.name == remote)
    {
        tokio.block_on(desk.user.remove_remote(&remote)).unwrap();
    }
    first.until("removed", |rt| {
        rt.state
            .model
            .remotes()
            .named(&remote)
            .is_none()
            .then_some(())
    });
    pair(&mut first, &studio, studio_way, PeerGrantPreset::Observe);
    remove(&desk);
    assert_eq!(
        peer_of(&tokio, &studio).grant.grant(),
        Some(PeerGrantPreset::Observe.grant())
    );
    first.close();
    second.close();
}

#[test]
fn window_verifies_a_real_invite_without_spending_it() {
    review_real_invite(ReviewAction::Cancel)
}
#[test]
fn only_pair_commits_and_refreshes_the_other_window() {
    review_real_invite(ReviewAction::Pair)
}
#[test]
fn offer_setup_separates_serving_consent_from_cancelling_pairing() {
    review_real_invite(ReviewAction::Serving)
}
#[test]
fn verified_offer_checkbox_commits_only_on_pair() {
    review_real_invite(ReviewAction::Offer)
}
enum ReviewAction {
    Cancel,
    Pair,
    Serving,
    Offer,
}
fn review_real_invite(action: ReviewAction) {
    use shaman_protocol::{IssueInviteRequest, Way};
    let tokio = runtime();
    let local = if matches!(action, ReviewAction::Offer) {
        offering_server(&tokio)
    } else {
        tokio.block_on(TestServer::start("review-desk"))
    };
    let studio = tokio.block_on(TestServer::start("review-studio"));
    if matches!(action, ReviewAction::Serving) {
        tokio.block_on(async {
            local
                .user
                .mutate_setting(shaman_protocol::SettingMutation::ServingListener {
                    value: Some(false),
                })
                .await
                .unwrap();
            local
                .user
                .administration()
                .ensure_identity(Default::default())
                .await
                .unwrap();
        });
    } else {
        tokio.block_on(local.enable_serving());
    }
    let address = tokio.block_on(studio.enable_serving());
    let issued = tokio
        .block_on(
            studio.user.issue_invite(
                IssueInviteRequest::offering(vec![Way::Direct(address)])
                    .granting(PeerGrantPreset::Observe.grant()),
            ),
        )
        .unwrap();
    let (mut window, _holder) = on_its_landing(&local);
    let (mut second, _second_holder) = on_its_landing(&local);
    second.until("second attached client", |rt| {
        rt.state.model.access_reading().ready.then_some(())
    });
    window.until("local snapshot", |rt| {
        rt.state.model.access_reading().ready.then_some(())
    });
    let memory = rune::clipboard::memory();
    window.rt.use_clipboard(&memory);
    press(&mut window.rt, "composer");
    window.rt.paste(issued.invite.0);
    window.until("verify machine", |rt| find(rt, "invite-connect.confirm-0"));
    assert_eq!(local.server.invite_requests(), 0);
    press(&mut window.rt, "invite-connect.confirm-0");
    window.until("offered access", |rt| find(rt, "invite-access-3"));
    second.pump();
    assert!(find(&second.rt, "invite-dialog").is_none());
    assert!(!second.rt.state.model.verification_open());
    assert!(second.rt.state.model.invite_review().is_none());
    assert!(window.rt.state.model.verified_invite().is_some());

    if matches!(action, ReviewAction::Serving) {
        press(&mut window.rt, "invite-serve.open-0");
        let switch = crate::settings::row_switch_key("serving.enabled");
        for decision in ["identity-setup-cancel", "identity-setup-accept"] {
            window.until("serving switch", |rt| find(rt, &switch));
            press(&mut window.rt, &switch);
            window.until("separate serving confirmation", |rt| find(rt, decision));
            assert!(
                !tokio
                    .block_on(local.user.serving_standing())
                    .unwrap()
                    .enabled
            );
            press(&mut window.rt, decision);
            window.until("confirmation closed", |rt| {
                find(rt, "identity-setup").is_none().then_some(())
            });
        }
        window.until("serving is running", |rt| {
            (rt.state.model.access_reading().running == Some(true)).then_some(())
        });
        window.rt.key(KeyEvent {
            key: Key::Escape,
            mods: Mods::default(),
        });
        window.until("return to verified review", |rt| find(rt, "invite-dialog"));
        assert!(!window.rt.state.model.offer_selected());
    }
    for (key, label) in [
        ("invite-settings.row.open-0", "Review listener"),
        ("invite-relay.open-0", "Review relay login and serving"),
    ] {
        let node = find(&window.rt, key).unwrap();
        assert_eq!(node.role, "button");
        assert_eq!(node.label.as_deref(), Some(label));
    }
    if matches!(action, ReviewAction::Offer | ReviewAction::Cancel) {
        // Only loopback is bound in this harness. Model the LAN reading on this
        // window while the server independently checks its test-only loopback way.
        window.rt.update(|w, _| {
            use shaman_client_model::{entrance::ClientEvent, events::ManagedEvent};
            let address = "192.0.2.1:8443".parse().unwrap();
            for event in [
                ManagedEvent::ServingListener(
                    shaman_protocol::ListenerState::Open { address },
                    true,
                ),
                ManagedEvent::ServingDirectAddresses(shaman_protocol::InviteSources {
                    addresses: vec![address],
                    ..Default::default()
                }),
            ] {
                let _ = w.model.apply(ClientEvent::Lifecycle {
                    event: Box::new(event),
                    moment: std::time::Instant::now(),
                });
            }
        });
        window.until("eligible offer", |rt| {
            find(rt, "invite-connect.pair-back.act-0")
        });
        press(&mut window.rt, "invite-connect.pair-back.act-0");
        assert!(window.rt.state.model.offer_selected());
        assert!(
            tokio
                .block_on(local.user.list_offers())
                .unwrap()
                .made
                .is_empty()
        );
        assert!(
            tokio
                .block_on(studio.user.list_offers())
                .unwrap()
                .held
                .is_empty()
        );
    }
    if matches!(action, ReviewAction::Pair | ReviewAction::Offer) {
        assert!(tokio.block_on(studio.user.list_peers()).unwrap().is_empty());
        press(&mut window.rt, "invite-connect.confirm-0");
        window.until("confirmed locally", |rt| find(rt, "invite-result"));
        if matches!(action, ReviewAction::Offer) {
            let made = tokio.block_on(local.user.list_offers()).unwrap();
            let held = tokio.block_on(studio.user.list_offers()).unwrap();
            assert_eq!(made.made[0].id, held.held[0].id);
            let waiting = find(&window.rt, "invite-result-detail-0").unwrap();
            assert!(waiting.label.unwrap().contains("Waiting for an answer"));
            assert_eq!(
                window.rt.state.model.outlook(),
                &shaman_protocol::Outlook::Local
            );
        }
        second.until("committed remote", |rt| {
            (rt.state.model.remotes().listed().len() == 1).then_some(())
        });
        assert!(second.rt.state.model.invite_review().is_none());
        let name = window.rt.state.model.paired_remote().unwrap().name.clone();
        window.until("remote listed", |rt| {
            rt.state.model.remotes().named(&name).map(|_| ())
        });
        press(&mut window.rt, "invite-outlook.select-0");
        assert_eq!(
            window.rt.state.model.outlook(),
            &shaman_protocol::Outlook::Remote(name)
        );
        assert_eq!(tokio.block_on(studio.user.list_peers()).unwrap().len(), 1);
        second.close();
        window.close();
        return;
    }
    second.close();
    assert_eq!(local.server.invite_requests(), 1);
    assert!(tokio.block_on(studio.user.list_peers()).unwrap().is_empty());
    press(&mut window.rt, "invite-connect.close-0");
    assert!(window.rt.state.model.invite_review().is_none());
    assert!(
        tokio
            .block_on(local.user.serving_standing())
            .unwrap()
            .enabled
    );
    assert!(
        tokio
            .block_on(local.user.list_offers())
            .unwrap()
            .made
            .is_empty()
    );
    assert!(
        tokio
            .block_on(studio.user.list_offers())
            .unwrap()
            .held
            .is_empty()
    );
    assert!(
        tokio
            .block_on(local.user.list_remotes())
            .unwrap()
            .is_empty()
    );
    window.close();
}

fn offering_server(tokio: &tokio::runtime::Runtime) -> TestServer {
    tokio.block_on(TestServer::start_with_provider(
        (
            tempfile::tempdir().unwrap(),
            tempfile::tempdir().unwrap(),
            tempfile::tempdir().unwrap(),
        ),
        "review-desk",
        Arc::new(Scripted::default()),
        true,
        |_, timings| *timings = timings.clone().with_pair_back_offering_loopback(),
        None,
    ))
}

/// The first POST reaches the real server and only its reply is lost. Watch
/// both attempts and the standing read before the terminal can show a notice.
async fn lose_first_offer_claim(local: &TestServer, id: uuid::Uuid) -> bool {
    use axum::{
        Json, Router,
        body::{Body, Bytes},
        response::IntoResponse,
        routing::{get, post},
    };
    use shaman_protocol::{OfferNoticeClaim, OfferNoticeClaimed};
    let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let mut descriptor = local.server.descriptor().clone();
    descriptor.base_url = format!("http://{}", listener.local_addr().unwrap());
    let (sent, mut seen) = tokio_mpsc::unbounded_channel();
    let first = Arc::new(AtomicBool::new(true));
    let claims = local.user.administration();
    let listing = claims.clone();
    let read = sent.clone();
    let router = Router::new()
        .route(
            &format!("/v1/pairing/offers/{id}/notice"),
            post(move |Json(request): Json<OfferNoticeClaim>| {
                let real = claims.clone();
                let sent = sent.clone();
                let first = first.clone();
                async move {
                    let claimed = real.claim_offer_notice(id, request.claimant).await.unwrap();
                    sent.send(Some(request.claimant)).unwrap();
                    if first.swap(false, Ordering::SeqCst) {
                        Body::from_stream(futures_util::stream::once(async {
                            Err::<Bytes, _>(std::io::Error::other("lost claim reply"))
                        }))
                        .into_response()
                    } else {
                        Json(OfferNoticeClaimed { claimed }).into_response()
                    }
                }
            }),
        )
        .route(
            "/v1/pairing/offers",
            get(move || {
                let listing = listing.clone();
                let read = read.clone();
                async move {
                    read.send(None).unwrap();
                    Json(listing.list_offers().await.unwrap())
                }
            }),
        );
    let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let admin = shaman_managed_client::Administration::new(
        shaman::managed_client::loopback_http_client(),
        tokio::sync::watch::channel(descriptor).1,
    );
    let (send, mut answers) = tokio_mpsc::unbounded_channel();
    let claimant = uuid::Uuid::new_v4();
    shaman_client_runtime::access::spawn_offer_notice_claim_with_retry(
        admin,
        id,
        claimant,
        send,
        |_, won| won,
        Duration::from_millis(2),
    );
    let won = tokio::time::timeout(PROGRESS_DEADLINE, answers.recv())
        .await
        .unwrap()
        .unwrap();
    task.abort();
    assert_eq!(seen.try_recv(), Ok(Some(claimant)));
    assert_eq!(seen.try_recv(), Ok(Some(claimant)));
    assert_eq!(seen.try_recv(), Ok(None));
    assert!(seen.try_recv().is_err());
    won
}

fn click_offer(window: &mut Served, key: &str) {
    window.until("control", |rt| find(rt, key));
    window
        .rt
        .update(|_, tx| tx.scroll_into_view_in(crate::settings::SETTINGS_LIST_KEY, key.to_owned()));
    for _ in 0..40 {
        window.pump();
    }
    press(&mut window.rt, key);
}
#[test]
fn terminal_and_window_follow_confirmed_withdrawal_and_reverse_completion() {
    use futures_util::FutureExt;
    use shaman::tui::{Application, ApplicationEvent};
    use shaman_client_model::client::ClientModel;
    let tokio = runtime();

    for complete in [false, true] {
        let local = offering_server(&tokio);
        let other = tokio.block_on(TestServer::start("reverse-studio"));
        let address = tokio.block_on(other.enable_serving());
        tokio.block_on(local.enable_serving());
        tokio.block_on(local.pair_with_choice("studio", &other, address, true));
        let mut stream = tokio
            .block_on(ManagedClient::connect(local.client_config()))
            .unwrap();
        let mut terminal = Application::default();
        let (mut window, _holder) = on_its_landing(&local);
        let mut both = |window: &mut Served, what: &str, ready: &dyn Fn(&ClientModel) -> bool| {
            window.until(what, |rt| {
                while let Some(event) = stream.next().now_or_never() {
                    terminal
                        .handle_event(ApplicationEvent::Managed(event.unwrap()))
                        .unwrap();
                }
                let current = |model: &ClientModel| {
                    model.access_reading().ready
                        && model.remotes().listed().len() == 1
                        && ready(model)
                };
                (current(&rt.state.model) && current(terminal.client_model())).then_some(())
            });
        };
        both(&mut window, "standing offer", &|m| {
            m.access_reading().offers.made.len() == 1
        });
        let id = window.rt.state.model.access_reading().offers.made[0].id;
        let pin = window.rt.state.model.remotes().listed()[0]
            .fingerprint
            .clone();
        if complete {
            tokio
                .block_on(other.user.administration().answer_offer(
                    id,
                    shaman_protocol::AnswerOfferRequest::Accept {
                        name: "desk".into(),
                        network_sharing: None,
                    },
                ))
                .unwrap();
            tokio.block_on(local.user.probe_remote("studio")).unwrap();
            both(&mut window, "reverse access", &|m| {
                m.access_reading().offers.made.is_empty()
                    && m.peers().iter().any(|p| p.fingerprint == pin)
            });
            assert_eq!(
                tokio.block_on(other.user.list_remotes()).unwrap()[0].name,
                "desk"
            );
        } else {
            press(&mut window.rt, crate::settings::GEAR_BUTTON_KEY);
            window
                .rt
                .update(|w, _| w.settings.group = SettingGroup::RemoteAccess);
            click_offer(&mut window, &peers::part_key(&pin, "manage"));
            click_offer(&mut window, &peers::part_key(&pin, "withdraw"));
            assert!(
                !tokio
                    .block_on(local.user.administration().list_offers())
                    .unwrap()
                    .made[0]
                    .withdrawn
            );
            click_offer(&mut window, &peers::part_key(&pin, "withdraw-confirm"));
            both(&mut window, "withdrawal", &|m| {
                m.access_reading().offers.made.iter().all(|o| o.withdrawn) && m.peers().is_empty()
            });
        }
        window.close();
    }
}

#[test]
fn terminal_and_window_check_an_interrupted_reverse_pairing_after_restart() {
    use shaman::tui::{
        Application, ApplicationEvent, ApplicationTransition, CommandId, SemanticCommandId as Id,
    };
    let tokio = runtime();
    let local = tokio.block_on(TestServer::start("check-studio"));
    let other = offering_server(&tokio);
    let address = tokio.block_on(local.enable_serving());
    tokio.block_on(other.enable_serving());
    tokio.block_on(other.pair_with_choice("studio", &local, address, true));
    tokio.block_on(other.stop_by_hand());
    let (state, root, data, channel) = tokio.block_on(local.stop_for_replacement());
    // Reopen exactly what a crash after starting redemption leaves on disk.
    let local = tokio.block_on(TestServer::start_with_provider(
        (state, root, data),
        channel,
        Arc::new(Scripted::default()),
        true,
        |dir, _| {
            let path = dir.join("peers.json");
            let mut peers: serde_json::Value =
                serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
            peers[0]["offer"]["standing"] = serde_json::json!({"redeeming":{"name":"desk"}});
            std::fs::write(path, serde_json::to_vec(&peers).unwrap()).unwrap();
        },
        None,
    ));
    let mut stream = tokio
        .block_on(ManagedClient::connect(local.client_config()))
        .unwrap();
    let mut terminal = Application::default();
    let (mut window, _holder) = on_its_landing(&local);
    tokio.block_on(async {
        tokio::time::timeout(PROGRESS_DEADLINE, async {
            while !terminal.client_model().access_reading().ready {
                terminal
                    .handle_event(ApplicationEvent::Managed(stream.next().await.unwrap()))
                    .unwrap();
            }
        })
        .await
        .unwrap();
    });
    let offer = terminal.client_model().access_reading().offers.held[0].clone();
    assert!(offer.is_paused());
    let invoke = |app: &mut Application, cmd| {
        app.handle_event(ApplicationEvent::Command(CommandId::InvokeSemantic(cmd)))
            .unwrap()
    };
    invoke(&mut terminal, Id::ConnectOpen);
    terminal
        .handle_event(ApplicationEvent::RemotesListed(Vec::new()))
        .unwrap();
    invoke(&mut terminal, Id::ConnectNext);
    let ApplicationTransition::AnswerOffer { id, answer } =
        invoke(&mut terminal, Id::ConnectCheckOffer)
    else {
        panic!("check pairing")
    };
    assert_eq!(answer, shaman_protocol::AnswerOfferRequest::Check);
    assert!(
        tokio
            .block_on(local.user.administration().answer_offer(id, answer))
            .is_err()
    );
    window.until("paused", |rt| {
        rt.state
            .model
            .access_reading()
            .offers
            .held
            .first()
            .filter(|o| o.is_paused())
            .cloned()
    });
    press(&mut window.rt, crate::settings::GEAR_BUTTON_KEY);
    window
        .rt
        .update(|w, _| w.settings.group = SettingGroup::RemoteAccess);

    click_offer(&mut window, &peers::part_key(&offer.fingerprint, "manage"));
    click_offer(
        &mut window,
        &peers::part_key(&offer.fingerprint, "review-offer"),
    );
    click_offer(&mut window, "settings-peer-offer-check");
    window.until("unresolved check", |rt| {
        find(rt, "settings-peer-offer-error").filter(|e| {
            e.label
                .as_deref()
                .is_some_and(|s| s.contains("No completed pairing"))
        })
    });
    assert!(window.rt.state.model.remotes().listed().is_empty());
    assert!(
        tokio
            .block_on(local.user.administration().list_offers())
            .unwrap()
            .held[0]
            .is_paused()
    );
    window.close();
}

#[test]
fn terminal_claims_once_and_both_clients_follow_offline_offer_answers() {
    use shaman::tui::{
        Application, ApplicationEvent, ApplicationTransition, CommandId, SemanticCommandId as Id,
    };
    let tokio = runtime();
    let local = tokio.block_on(TestServer::start("shared-offer"));
    let other = offering_server(&tokio);
    let address = tokio.block_on(local.enable_serving());
    tokio.block_on(other.enable_serving());
    let mut stream = tokio
        .block_on(ManagedClient::connect(local.client_config()))
        .unwrap();
    let mut terminal = Application::default();
    let (mut window, _holder) = on_its_landing(&local);
    window.until("local ready", |rt| {
        rt.state.model.access_reading().ready.then_some(())
    });
    // Settings obscures the notice strip, so only the terminal can claim.
    press(&mut window.rt, crate::settings::GEAR_BUTTON_KEY);
    window
        .rt
        .update(|w, _| w.settings.group = SettingGroup::RemoteAccess);
    tokio.block_on(other.pair_with_choice("studio", &local, address, true));
    tokio.block_on(other.stop_by_hand());
    let mut follow = |terminal: &mut Application,
                      ready: &dyn Fn(&[shaman_protocol::HeldOffer]) -> bool| {
        tokio.block_on(async {
            tokio::time::timeout(PROGRESS_DEADLINE, async {
                loop {
                    let access = terminal.client_model().access_reading();
                    if access.ready && ready(&access.offers.held) {
                        break;
                    }
                    terminal
                        .handle_event(ApplicationEvent::Managed(stream.next().await.unwrap()))
                        .unwrap();
                }
            })
            .await
            .unwrap();
        });
    };
    follow(&mut terminal, &|held| {
        held.first().is_some_and(|o| o.notice)
    });
    let offer = terminal.client_model().access_reading().offers.held[0].clone();
    let id = offer.id;
    window.until("same offer", |rt| {
        rt.state
            .model
            .access_reading()
            .offers
            .held
            .iter()
            .find(|o| o.id == id)
            .cloned()
    });
    assert!(terminal.take_offer_notice_claims().is_empty());
    ratatui::Terminal::new(ratatui::backend::TestBackend::new(110, 30))
        .unwrap()
        .draw(|f| terminal.render(f))
        .unwrap();
    assert_eq!(terminal.take_offer_notice_claims(), vec![id]);
    let claimed = tokio.block_on(lose_first_offer_claim(&local, id));
    assert!(claimed);
    follow(&mut terminal, &|held| {
        held.first().is_some_and(|o| !o.notice)
    });
    terminal
        .handle_event(ApplicationEvent::OfferNoticeClaimed { id, claimed })
        .unwrap();
    window.until("claim observed", |rt| {
        rt.state
            .model
            .access_reading()
            .offers
            .held
            .first()
            .filter(|o| !o.notice)
            .cloned()
    });
    assert!(window.rt.state.pending_offer_claim().is_none());

    let manage = peers::part_key(&offer.fingerprint, "manage");
    let review = peers::part_key(&offer.fingerprint, "review-offer");
    click_offer(&mut window, &manage);
    click_offer(&mut window, &review);
    click_offer(&mut window, "settings-peer-offer-accept");
    follow(&mut terminal, &|held| {
        held.first().is_some_and(|o| o.answer.is_some())
    });
    window.until("accepted and focused", |rt| {
        find(rt, &review).filter(|e| e.focused)
    });
    click_offer(&mut window, &review);
    window.until("rename focused", |rt| {
        find(rt, "settings-peer-offer-name").filter(|e| e.focused)
    });
    for key in [Key::End, Key::Text("2".into())] {
        window.rt.key(KeyEvent {
            key,
            mods: Mods::default(),
        });
        window.pump();
    }
    click_offer(&mut window, "settings-peer-offer-accept");
    let original = offer.offered_name;
    let renamed = format!("{original}2");
    follow(&mut terminal, &|held| {
        held.first()
            .and_then(|o| o.answer.as_ref())
            .is_some_and(|a| a.name == renamed)
    });
    window.until("rename applied", |rt| find(rt, &review));
    window
        .rt
        .update(|_, tx| tx.focus_when_shown(manage.clone(), true));
    window.until("focus outside review", |rt| {
        find(rt, &manage).filter(|e| e.focused)
    });
    let invoke = |app: &mut Application, cmd| {
        app.handle_event(ApplicationEvent::Command(CommandId::InvokeSemantic(cmd)))
            .unwrap()
    };
    invoke(&mut terminal, Id::ConnectOpen);
    terminal
        .handle_event(ApplicationEvent::RemotesListed(Vec::new()))
        .unwrap();
    invoke(&mut terminal, Id::ConnectNext);
    invoke(&mut terminal, Id::ConnectDeclineOffer);
    let ApplicationTransition::AnswerOffer { id, answer } =
        invoke(&mut terminal, Id::ConnectDeclineOffer)
    else {
        panic!("terminal cancellation")
    };
    assert_eq!(
        answer,
        shaman_protocol::AnswerOfferRequest::Cancel { expected: renamed }
    );
    tokio
        .block_on(local.user.administration().answer_offer(id, answer))
        .unwrap();
    terminal
        .handle_event(ApplicationEvent::OfferAnswered { id, error: None })
        .unwrap();
    follow(&mut terminal, &|held| held.is_empty());
    window.until("cancelled", |rt| {
        rt.state
            .model
            .access_reading()
            .offers
            .held
            .is_empty()
            .then_some(())
    });
    assert!(find(&window.rt, &manage).unwrap().focused);
    assert!(terminal.client_model().remotes().listed().is_empty());
    window.close();
}

#[test]
fn terminal_observes_standing_but_only_the_issuing_window_receives_the_invite() {
    race_live_invite(false);
}
#[test]
fn window_observes_a_terminal_invite_and_races_spend_with_checked_replacement() {
    race_live_invite(true);
}

fn race_live_invite(terminal_issues: bool) {
    use crate::run::own::OwnAnswer;
    use futures_util::FutureExt;
    use shaman::tui::{Application, ApplicationEvent};
    use shaman::tui::{ApplicationTransition, CommandId, SemanticCommandId as Id};
    use shaman_client_model::access::PeerAnswer;
    use shaman_client_model::invite_ways::IssueFailure;
    use shaman_protocol::{IssueInviteRequest, Way};
    let tokio = runtime();
    let local = tokio.block_on(TestServer::start("invite-both"));
    let address = tokio.block_on(local.enable_serving());
    let mut stream = tokio
        .block_on(ManagedClient::connect(local.client_config()))
        .unwrap();
    let mut terminal = Application::default();
    let (mut window, _holder) = on_its_landing(&local);
    let mut drain = |terminal: &mut Application| {
        while let Some(event) = stream.next().now_or_never() {
            terminal
                .handle_event(ApplicationEvent::Managed(event.unwrap()))
                .unwrap();
        }
    };
    window.until("both attached", |rt| {
        drain(&mut terminal);
        (rt.state.model.access_reading().ready && terminal.client_model().access_reading().ready)
            .then_some(())
    });
    let local_admin = local.user.administration();
    let mut review = IssueInviteRequest::offering(vec![Way::Direct(address)])
        .granting(PeerGrantPreset::Observe.grant());
    review.reviewed_invite = Some(0);
    let prior = tokio
        .block_on(shaman_client_runtime::access::issue_invite(
            &local_admin,
            review.clone(),
        ))
        .unwrap();
    let now = window.rt.state.invite_now();
    window.until("both saw the predecessor", |rt| {
        drain(&mut terminal);
        (terminal.client_model().live_serial(now) == Some(prior.serial)
            && rt.state.model.live_serial(now) == Some(prior.serial))
        .then_some(())
    });
    let invoke = |app: &mut Application, id| {
        app.handle_event(ApplicationEvent::Command(CommandId::InvokeSemantic(id)))
            .unwrap()
    };
    invoke(&mut terminal, Id::ServeOpen);
    invoke(&mut terminal, Id::ServeEndInvite);
    let ApplicationTransition::Peers(stale_cancel) = invoke(&mut terminal, Id::ServeEndInvite)
    else {
        panic!("confirmed cancellation")
    };
    // Hold that request in transit while both clients review a successor.
    invoke(&mut terminal, Id::ServeOpen);
    let terminal_review = |app: &mut Application| {
        let ApplicationTransition::BeginServing { request, .. } = invoke(app, Id::ServeIssueInvite)
        else {
            panic!("begin review")
        };
        // The chooser excludes loopback. Use a host-only candidate for the review,
        // then substitute the test server's loopback transport at dispatch.
        app.handle_event(ApplicationEvent::ServingPrepared {
            request,
            candidates: vec![Way::Wsl { port: 123 }],
            addresses_unavailable: None,
        })
        .unwrap();
        invoke(app, Id::ServeConfirm);
        let ApplicationTransition::IssueInvite {
            request,
            mut issuance,
        } = invoke(app, Id::ServeConfirm)
        else {
            panic!("confirm replacement")
        };
        issuance.ways = vec![Way::Direct(address)];
        (request, issuance)
    };
    let window_review = |window: &mut Served| {
        let id = uuid::Uuid::new_v4();
        let mut request = review.clone();
        window.rt.update(|w, _| {
            request.reviewed_invite = w.model.live_serial(now);
            assert!(w.model.track_issuance(id, &request));
        });
        (id, request)
    };
    let (id, terminal_request, checked) = if terminal_issues {
        let (request, checked) = terminal_review(&mut terminal);
        (None, Some(request), checked)
    } else {
        let (id, checked) = window_review(&mut window);
        (Some(id), None, checked)
    };
    assert_eq!(checked.reviewed_invite, Some(prior.serial));
    let invite = tokio
        .block_on(shaman_client_runtime::access::issue_invite(
            &local_admin,
            checked.clone(),
        ))
        .unwrap();
    let serial = invite.serial;
    let secret = invite.invite.0.clone();
    if let Some(request) = terminal_request {
        terminal
            .handle_event(ApplicationEvent::InviteIssued { request, invite })
            .unwrap();
    } else {
        crate::testing::hand_own(
            &mut window.rt,
            OwnAnswer::InviteIssued(id.unwrap(), Ok(invite)),
        );
    }
    assert!(matches!(
        tokio.block_on(shaman_client_runtime::access::issue_invite(
            &local_admin,
            checked
        )),
        Err(IssueFailure::Refused(_))
    ));
    window.until("both know the same standing", |rt| {
        drain(&mut terminal);
        (rt.state.model.access_reading().invite.serial == serial
            && terminal.client_model().access_reading().invite.serial == serial)
            .then_some(())
    });
    assert_eq!(
        terminal.client_model().private_invite(now).is_some(),
        terminal_issues
    );
    assert_eq!(
        window.rt.state.model.private_invite(now).is_none(),
        terminal_issues
    );
    for model in [&window.rt.state.model, terminal.client_model()] {
        assert!(!format!("{model:?}").contains(&secret));
        assert!(!format!("{:?}", model.access_reading()).contains(&secret));
    }
    // Both clients saw the same invite. Race spending it against a checked
    // replacement and lose the issuance reply before either stream is drained.
    let recipient = tokio.block_on(TestServer::start("invite-recipient"));
    let replacement = if terminal_issues {
        window_review(&mut window).1
    } else {
        terminal_review(&mut terminal).1
    };
    assert_eq!(replacement.reviewed_invite, Some(serial));
    let spend = shaman_protocol::RedeemInviteRequest {
        invite: secret.into(),
        name: Some("office".into()),
        ways: vec![Way::Direct(address)],
        pair_back: false,
        network_sharing: None,
        network_sharing_reviewed: false,
        acked_serving_share: None,
        pair_back_grant: None,
        pair_back_network_sharing: None,
        pair_back_reviewed: false,
    };
    let (spent, replaced, cancelled) = tokio.block_on(futures_util::future::join3(
        recipient.user.redeem_invite(spend),
        shaman_client_runtime::access::issue_invite(&local_admin, replacement.clone()),
        shaman_client_runtime::access::answer_peer(&local_admin, stale_cancel, |_| ()),
    ));
    assert!(matches!(
        cancelled,
        PeerAnswer::Removed {
            result: Err(()),
            ..
        }
    ));
    assert_ne!(spent.is_ok(), replaced.is_ok());
    let successor = replaced.ok().map(|i| i.serial);
    assert!(tokio.block_on(local_admin.end_invite(serial)).is_err());
    assert!(
        tokio
            .block_on(shaman_client_runtime::access::issue_invite(
                &local_admin,
                replacement
            ))
            .is_err()
    );
    window.until("both withdrew the old invite", |rt| {
        drain(&mut terminal);
        let model = &rt.state.model;
        (model.access_reading().invite == terminal.client_model().access_reading().invite
            && model.live_serial(now) == successor
            && model.private_invite(now).is_none())
        .then_some(())
    });
    assert!(terminal.client_model().private_invite(now).is_none());
    if let Some(serial) = successor {
        tokio.block_on(local_admin.end_invite(serial)).unwrap();
        window.until("both saw cancellation", |rt| {
            drain(&mut terminal);
            (rt.state.model.live_serial(now).is_none()
                && terminal.client_model().live_serial(now).is_none())
            .then_some(())
        });
    }
    window.close();
}

#[test]
fn desktop_qr_pairs_the_scanning_phone_until_its_access_is_removed() {
    use crate::run::own::OwnAnswer;
    use shaman_protocol::{IssueInviteRequest, Way};
    let tokio = runtime();
    let local = tokio.block_on(TestServer::start("invite-qr-issuer"));
    let address = tokio.block_on(local.enable_serving());
    let (mut window, _holder) = on_its_landing(&local);
    window.until("attached", |rt| {
        rt.state.model.access_reading().ready.then_some(())
    });
    let mut review = IssueInviteRequest::offering(vec![Way::Direct(address)])
        .granting(PeerGrantPreset::Observe.grant());
    review.reviewed_invite = Some(0);
    let id = uuid::Uuid::new_v4();
    window.rt.update(|w, tx| {
        w.open_settings(tx);
        w.show_settings_group(SettingGroup::RemoteAccess, true, tx);
        w.model
            .choose_delivery(shaman_client_model::commands::SemanticCommandId::ServeInvitePhone);
        assert!(w.model.track_issuance(id, &review));
    });
    let local_admin = local.user.administration();
    let issue = || shaman_client_runtime::access::issue_invite(&local_admin, review.clone());
    // Hold the window's stream until the real HTTP reply has been handled.
    let invite = tokio.block_on(issue()).unwrap();
    let secret = invite.invite.0.clone();
    crate::testing::hand_own(&mut window.rt, OwnAnswer::InviteIssued(id, Ok(invite)));
    window.until("private QR", |rt| find(rt, "invite-qr"));
    let scanned = window
        .rt
        .state
        .settings
        .serving
        .drawn_invite()
        .expect("read the displayed pixels");
    assert_eq!(scanned, secret);
    assert!(tokio.block_on(local.user.list_peers()).unwrap().is_empty());

    let phone = tokio.block_on(TestServer::start("invite-phone"));
    let holder = tempfile::tempdir().unwrap();
    let session = tokio.block_on(local.begin(&workspace(&holder), "Read on phone"));
    tokio.block_on(async {
        let admin = phone.user.administration();
        let verified = admin
            .verify_invite(shaman_protocol::PrepareInviteRequest {
                invite: scanned.clone().into(),
                ways: vec![],
            })
            .await
            .unwrap();
        assert!(local.user.list_peers().await.unwrap().is_empty());
        admin
            .accept_review(
                verified.reference,
                shaman_protocol::RedeemInviteRequest::unreviewed(
                    scanned.into(),
                    Some("studio".into()),
                    vec![],
                    false,
                ),
            )
            .await
            .unwrap();
        let shaman_protocol::InviteCompletion::Saved(saved) =
            admin.confirmation_status(verified.reference).await.unwrap()
        else {
            panic!("the phone saved its pairing");
        };
        let remote = phone
            .user
            .outlook(shaman_protocol::Outlook::Remote(saved.name));
        assert_eq!(
            remote.read_session(session).await.unwrap().session.id,
            session
        );
        assert!(remote.set_session_title(session, "Denied").await.is_err());
        let peer = local.user.list_peers().await.unwrap().remove(0);
        assert_eq!(peer.grant.grant(), Some(PeerGrantPreset::Observe.grant()));
        local.user.remove_peer(&peer.id).await.unwrap();
        assert!(local.user.list_peers().await.unwrap().is_empty());
        assert!(remote.read_session(session).await.is_err());
    });
    window.until("redemption removes QR", |rt| {
        (!rt.state.model.issuance().showing_qr && find(rt, "invite-qr").is_none()).then_some(())
    });
    window.close();
}
