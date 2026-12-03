//! What an event a Client is handed says of itself, with no Server.

use shaman_protocol::{
    SessionCreated, SessionId, SessionTitleChanged, SessionUsageChanged, SessionWorkingChanged,
};

use super::ManagedEvent;

#[test]
fn a_creation_and_a_total_moving_are_not_drawn_as_they_land() {
    let session_id = SessionId::new();
    let created = ManagedEvent::SessionCreated(SessionCreated { session_id });
    let usage = ManagedEvent::SessionUsageChanged(SessionUsageChanged {
        session_id,
        total_usage: None,
        own_cost: None,
    });

    assert!(!created.is_drawn_on_arrival());
    assert!(!usage.is_drawn_on_arrival());
    assert!(ManagedEvent::Connecting.is_drawn_on_arrival());
}

#[test]
fn what_moves_the_catalog_is_the_body_of_work_and_not_a_total() {
    let session_id = SessionId::new();
    let moving = [
        ManagedEvent::SessionCreated(SessionCreated { session_id }),
        ManagedEvent::SessionTitleChanged(SessionTitleChanged {
            session_id,
            title: "Renamed".to_owned(),
            title_pending: false,
            icon: None,
        }),
        ManagedEvent::SessionWorkingChanged(SessionWorkingChanged {
            session_id,
            working_since: None,
        }),
    ];
    for event in moving {
        assert!(event.moves_the_session_catalog(), "{event:?}");
    }

    let still = [
        ManagedEvent::SessionUsageChanged(SessionUsageChanged {
            session_id,
            total_usage: None,
            own_cost: None,
        }),
        ManagedEvent::Connecting,
        ManagedEvent::RemoteRecovered,
        ManagedEvent::ChangeSkipped,
    ];
    for event in still {
        assert!(!event.moves_the_session_catalog(), "{event:?}");
    }
}
