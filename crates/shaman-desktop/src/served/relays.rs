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
    let mut follow = |app: &mut Application, present: bool| {
        tokio.block_on(async {
            tokio::time::timeout(PROGRESS_DEADLINE, async {
                loop {
                    let access = app.client_model().access_reading();
                    if access.ready
                        && access.relays.as_ref().is_some_and(|l| {
                            l.relays.iter().any(|r| r.address == ADDRESS) == present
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
    follow(&mut terminal, false);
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
    follow(&mut terminal, true);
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
    follow(&mut terminal, false);
    assert!(
        terminal
            .client_model()
            .access_reading()
            .entries
            .review
            .is_none()
    );
    add(&mut window);
    follow(&mut terminal, true);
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
