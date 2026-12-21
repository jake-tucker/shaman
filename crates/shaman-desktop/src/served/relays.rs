//! Two independently attached clients share only the real local server.
use super::*;
use crate::settings::SETTINGS_LIST_KEY;
use shaman::tui::{
    Application, ApplicationEvent, ApplicationTransition, CommandId, SemanticCommandId,
};

fn show(window: &mut Served, key: &'static str) {
    window
        .rt
        .update(move |_, tx| tx.scroll_into_view_in(SETTINGS_LIST_KEY, key));
    for _ in 0..40 {
        window.pump();
    }
}

#[test]
fn desktop_removal_and_readdition_retire_a_terminal_review_at_the_same_address() {
    let tokio = runtime();
    let server = tokio.block_on(TestServer::start("desktop-relays"));
    let mut stream = tokio
        .block_on(ManagedClient::connect(server.client_config()))
        .unwrap();
    let mut terminal = Application::default();
    let (mut window, _holder) = on_its_landing(&server);
    const ADDRESS: &str = "https://relay.example";
    const ACTION: &str = "relay-entry-action-https://relay.example";
    let mut follow = |app: &mut Application, choice: Option<bool>| {
        tokio.block_on(async {
            tokio::time::timeout(PROGRESS_DEADLINE, async {
                loop {
                    let access = app.client_model().access_reading();
                    if access.ready
                        && access.relays.as_ref().is_some_and(|l| {
                            l.relays
                                .iter()
                                .find(|r| r.address == ADDRESS)
                                .map(|r| r.serve_through)
                                == choice
                        })
                    {
                        break;
                    }
                    let event = stream.next().await.unwrap();
                    app.handle_event(ApplicationEvent::Managed(event)).unwrap();
                }
            })
            .await
            .expect("terminal sees the relay change")
        });
    };
    let invoke = |app: &mut Application, id| {
        app.handle_event(ApplicationEvent::Command(CommandId::InvokeSemantic(id)))
            .unwrap()
    };
    follow(&mut terminal, None);
    window.until("desktop receives its access snapshot", |rt| {
        rt.state.model.access_reading().ready.then_some(())
    });
    window.rt.update(|w, tx| {
        w.open_relays(tx);
    });
    window.until("local relay list", |rt| {
        (!rt.state.model.access_reading().entries.busy()).then_some(())
    });
    let add = |window: &mut Served| {
        window
            .rt
            .update(|w, _| w.settings.relay_input = rune::TextEdit::new(ADDRESS));
        show(window, "relay-entry-add");
        press(&mut window.rt, "relay-entry-add");
        window.until("desktop lists the added entry", |rt| {
            find(rt, ACTION).filter(|_| !rt.state.model.access_reading().entries.busy())
        });
    };
    add(&mut window);
    follow(&mut terminal, Some(false));
    let ApplicationTransition::ListRelays(request) =
        invoke(&mut terminal, SemanticCommandId::RelayOpen)
    else {
        panic!("open the terminal list")
    };
    let listing = tokio.block_on(server.user.list_relays()).unwrap();
    assert!(!listing.relays[0].serve_through && listing.relays[0].login.is_none());
    terminal
        .handle_event(ApplicationEvent::RelaysListed { request, listing })
        .unwrap();
    // Both clients review the same choice. Only the desktop confirms.
    assert_eq!(
        invoke(&mut terminal, SemanticCommandId::RelayServeThroughToggle),
        ApplicationTransition::Continue
    );
    assert!(
        terminal
            .client_model()
            .access_reading()
            .entries
            .serving_review
            .is_some()
    );
    const SERVE: &str = "relay-serve-https://relay.example";
    window
        .rt
        .update(|w, _| w.settings.relay_input = rune::TextEdit::new("https://draft.example"));
    for _ in 0..2 {
        show(&mut window, SERVE);
        press(&mut window.rt, SERVE);
    }
    window.until("desktop confirms preference without login", |rt| {
        let access = rt.state.model.access_reading();
        let row = access.relays.as_ref()?.relays.first()?;
        (row.serve_through && row.login.is_none() && !access.entries.busy()).then_some(())
    });
    assert_eq!(
        window.rt.state.settings.relay_input.text,
        "https://draft.example"
    );
    follow(&mut terminal, Some(true));
    assert!(
        terminal
            .client_model()
            .access_reading()
            .entries
            .serving_review
            .is_none()
    );
    assert_eq!(
        invoke(&mut terminal, SemanticCommandId::RelayRemove),
        ApplicationTransition::Continue
    );
    assert!(
        terminal
            .client_model()
            .access_reading()
            .entries
            .review
            .is_some()
    );
    show(&mut window, ACTION);
    press(&mut window.rt, ACTION);
    assert!(
        window
            .rt
            .state
            .model
            .access_reading()
            .entries
            .review
            .is_some()
    );
    show(&mut window, ACTION);
    press(&mut window.rt, ACTION);
    window.until("desktop removes the entry", |rt| {
        (find(rt, ACTION).is_none() && !rt.state.model.access_reading().entries.busy())
            .then_some(())
    });
    follow(&mut terminal, None);
    assert!(
        terminal
            .client_model()
            .access_reading()
            .entries
            .review
            .is_none()
    );
    add(&mut window);
    follow(&mut terminal, Some(false));
    assert_eq!(
        invoke(&mut terminal, SemanticCommandId::RelayRemove),
        ApplicationTransition::Continue
    );
    assert_eq!(
        tokio
            .block_on(server.user.list_relays())
            .unwrap()
            .relays
            .len(),
        1
    );
    window.close();
}

#[test]
fn explicit_pairing_leaves_a_configured_relay_without_login_untouched() {
    let tokio = runtime();
    let server = tokio.block_on(TestServer::start("pair-discovery"));
    tokio
        .block_on(server.user.add_relay("https://relay.example"))
        .unwrap();
    let (mut window, _holder) = on_its_landing(&server);
    window.until("passive access snapshot", |rt| {
        rt.state.model.access_reading().ready.then_some(())
    });
    assert!(window.rt.state.model.discovery.request().is_none());
    window.rt.update(|w, tx| {
        assert!(w.run_command(SemanticCommandId::PairOpen, tx));
    });
    window.until("relay needs login, paste stays available", |rt| {
        let discovery = &rt.state.model.discovery;
        (matches!(
            discovery.groups().first()?.state,
            shaman_client_model::discovery::GroupState::LoginNeeded
        ) && !discovery.is_looking())
        .then_some(())?;
        find(rt, "invite-retry")
    });
    let listing = tokio.block_on(server.user.list_relays()).unwrap();
    assert!(listing.relays[0].login.is_none());
    assert!(!listing.relays[0].serve_through);
    assert_eq!(
        tokio
            .block_on(server.user.administration().identity_status(false))
            .unwrap()
            .backing,
        shaman_protocol::IdentityBacking::None
    );
    window.close();
}

/// Reserve the public address before starting the relay, so the address it
/// authenticates is also the one both servers actually dial.
pub(super) struct DiscoveryRelay {
    pub(super) address: String,
    provider: Arc<shaman_relay::ScriptedProvider>,
    relay: shaman_relay::RunningRelay,
    route: tokio::task::JoinHandle<()>,
    _db: tempfile::TempDir,
}

impl DiscoveryRelay {
    pub(super) async fn start() -> Self {
        use shaman_relay::{Admission, AdmissionRule, RelayConfig, ScriptedProvider};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        let db = tempfile::tempdir().unwrap();
        let provider = Arc::new(ScriptedProvider::new());
        let config = RelayConfig::new(
            (std::net::Ipv4Addr::LOCALHOST, 0).into(),
            db.path().join("relay.db"),
            &address,
        )
        .with_admission(Admission::by([provider.clone() as Arc<dyn AdmissionRule>]));
        let relay = shaman_relay::start(config, provider.clone()).await.unwrap();
        let dest = relay.address();
        let route = tokio::spawn(async move {
            while let Ok((mut client, _)) = listener.accept().await {
                tokio::spawn(async move {
                    if let Ok(mut server) = tokio::net::TcpStream::connect(dest).await {
                        let _ = tokio::io::copy_bidirectional(&mut client, &mut server).await;
                    }
                });
            }
        });
        Self {
            address,
            provider,
            relay,
            route,
            _db: db,
        }
    }
    pub(super) async fn login(&self, user: &ManagedClient) {
        user.add_relay(&self.address).await.unwrap();
        let login = user.begin_relay_login(&self.address).await.unwrap();
        assert!(self.provider.approve(
            &login.instructions.unwrap().user_code,
            shaman_relay::Identity {
                subject: "a".into(),
                username: "desk".into()
            }
        ));
        user.follow_relay_login(&self.address).await.unwrap();
    }
    pub(super) async fn stop(self) {
        self.route.abort();
        self.relay.shutdown().await.unwrap();
    }
}

#[test]
fn remote_outlook_and_terminal_search_only_the_local_servers_logins() {
    use shaman_client_model::discovery::{Answer, GroupState};
    use shaman_protocol::Outlook;
    let rt = runtime();
    let local = rt.block_on(TestServer::start_with_provider(
        (
            tempfile::tempdir().unwrap(),
            tempfile::tempdir().unwrap(),
            tempfile::tempdir().unwrap(),
        ),
        "search-local",
        Arc::new(Scripted::default()),
        true,
        |_, timings| {
            *timings = timings
                .clone()
                .with_relay_answer_timeout(Duration::from_millis(800))
        },
        None,
    ));
    let studio = rt.block_on(TestServer::start("search-studio"));
    let phone = rt.block_on(TestServer::start("search-phone"));
    let address = rt.block_on(studio.enable_serving());
    rt.block_on(local.pair_with("studio", &studio, address));
    let good = rt.block_on(DiscoveryRelay::start());
    let broken = rt.block_on(DiscoveryRelay::start());
    rt.block_on(good.login(&local.user));
    rt.block_on(good.login(&phone.user));
    rt.block_on(broken.login(&local.user));
    rt.block_on(broken.stop());
    let remotes = rt.block_on(local.user.list_remotes()).unwrap();
    let (mut window, _holder) = on_its_landing(&local);
    window.until("saved remote", |rt| {
        rt.state.model.remotes().named("studio").map(|_| ())
    });
    window.rt.update(|w, tx| {
        w.turn_outlook(Outlook::Remote("studio".into()));
        assert!(w.run_command(SemanticCommandId::PairOpen, tx));
    });
    let mut stream = rt
        .block_on(ManagedClient::connect(local.client_config()))
        .unwrap();
    let mut tui = Application::default();
    rt.block_on(async {
        tokio::time::timeout(PROGRESS_DEADLINE, async {
            while !tui.client_model().access_reading().ready {
                tui.handle_event(ApplicationEvent::Managed(stream.next().await.unwrap()))
                    .unwrap();
            }
        })
        .await
    })
    .unwrap();
    let ApplicationTransition::BeginPairing(id) = tui
        .handle_event(ApplicationEvent::Command(CommandId::InvokeSemantic(
            SemanticCommandId::PairOpen,
        )))
        .unwrap()
    else {
        panic!("open pairing")
    };
    let listing = rt.block_on(stream.list_relays()).unwrap();
    tui.handle_event(ApplicationEvent::Discovery(
        id,
        Answer::Listing((&listing).into()),
    ))
    .unwrap();
    for relay in &listing.relays {
        let report = rt
            .block_on(stream.list_relay_machines(&relay.address))
            .unwrap();
        tui.handle_event(ApplicationEvent::Discovery(id, Answer::Report(report)))
            .unwrap();
    }
    window.until("desktop received both independent replies", |rt| {
        let found = &rt.state.model.discovery;
        (!found.is_looking() && found.groups().len() == 2).then_some(())
    });
    let found = &window.rt.state.model.discovery;
    assert_eq!(found.machines().count(), 1, "only the other login");
    assert_eq!(
        found.machines().next().unwrap().also_at,
        std::slice::from_ref(&good.address)
    );
    assert!(
        found
            .groups()
            .iter()
            .any(|g| matches!(g.state, GroupState::Unreachable(_)))
    );
    assert!(found.machines().eq(tui.client_model().discovery.machines()));
    assert_eq!(
        rt.block_on(local.user.list_remotes()).unwrap().len(),
        remotes.len()
    );
    assert!(rt.block_on(phone.user.list_peers()).unwrap().is_empty());
    window.close();
    rt.block_on(good.stop());
}
