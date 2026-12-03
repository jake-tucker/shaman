//! The projection of one Session's stream, with no Server: updates in, the
//! Session as it lands out.

use shaman_protocol::{SessionChange, SessionId, SessionRevision, SessionUpdate};

use super::SessionProjection;
use crate::fixtures::snapshot;

fn retitle(session_id: SessionId, revision: u64, title: &str) -> SessionUpdate {
    SessionUpdate {
        session_id,
        revision: SessionRevision(revision),
        changes: vec![SessionChange::TitleChanged {
            title: title.to_owned(),
            title_pending: false,
            icon: None,
        }],
    }
}

#[test]
fn an_update_past_the_snapshot_lands_and_one_it_covers_is_passed_over() {
    let mut projection = SessionProjection::new(snapshot());
    let session_id = projection.session_id();

    assert_eq!(projection.apply(retitle(session_id, 2, "First")), Ok(true));
    assert_eq!(projection.snapshot().title, "First");
    assert_eq!(projection.snapshot().revision, SessionRevision(2));

    // A snapshot read out of band can land ahead of the stream, whose updates
    // up to it then say nothing new.
    assert_eq!(projection.apply(retitle(session_id, 2, "Again")), Ok(false));
    assert_eq!(projection.snapshot().title, "First");
}

#[test]
fn an_update_for_another_session_is_refused_and_moves_nothing() {
    let mut projection = SessionProjection::new(snapshot());

    let refused = projection.apply(retitle(SessionId::new(), 2, "Elsewhere"));

    assert!(refused.is_err());
    assert_eq!(projection.snapshot().title, "");
    assert_eq!(projection.snapshot().revision, SessionRevision::INITIAL);
}
