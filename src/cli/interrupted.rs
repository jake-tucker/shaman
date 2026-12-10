//! Which Sessions restarting their Server interrupts: those at work, and those
//! Monitoring what a Provider runs, whose process ends with the Server's. A
//! Watch the Server itself runs of a pull request is stored, and goes on once
//! it is back (ADR-0111), so a Session only that holds loses nothing.

use crate::{
    managed_client::SessionCommands,
    protocol::{SessionListItem, WatchKind, WatchSummary},
};

/// Whether a restart interrupts a listed Session.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Interrupted {
    Yes,
    No,
    /// It is Monitoring, and a pull request's Watch holds it, which its
    /// listing does not tell from one a Provider runs beside that.
    Perhaps,
}

impl Interrupted {
    fn of(session: &SessionListItem) -> Self {
        if session.working_since().is_some() {
            return Self::Yes;
        }
        if session.monitoring_since().is_none() {
            return Self::No;
        }
        let holds = session.readable().is_some_and(|summary| {
            summary
                .linked_pull_requests
                .iter()
                .any(|link| link.watch.is_some_and(|watch| watch.holding))
        });
        if holds { Self::Perhaps } else { Self::Yes }
    }
}

fn any_ends_with_its_provider(watches: &[WatchSummary]) -> bool {
    watches
        .iter()
        .any(|watch| watch.kind != WatchKind::PullRequest)
}

/// How many of `sessions`, as the Server `commands` reaches lists them, its
/// restart interrupts. One that cannot be read is counted, as nothing says
/// that it loses nothing.
pub(super) async fn interrupted_by_a_restart(
    commands: &SessionCommands,
    sessions: &[SessionListItem],
) -> usize {
    let mut interrupted = 0;
    for session in sessions {
        interrupted += usize::from(match Interrupted::of(session) {
            Interrupted::Yes => true,
            Interrupted::No => false,
            Interrupted::Perhaps => commands
                .read_session(session.id())
                .await
                .map_or(true, |read| any_ends_with_its_provider(&read.watches)),
        });
    }
    interrupted
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::protocol::SessionId;

    /// A Session as a Server lists it, `working` and `monitoring` since
    /// whenever, and whether a pull request's Watch holds it.
    fn listed(working: bool, monitoring: bool, holding: Option<bool>) -> SessionListItem {
        let session = shaman_client::testing::session_snapshot(SessionId::new(), 1).session;
        let mut summary = serde_json::to_value(session).unwrap();
        for (field, value) in [
            ("title", json!("Fix it")),
            ("created_at", json!(1)),
            ("updated_at", json!(2)),
            ("working_since", json!(working.then_some(5))),
            ("monitoring_since", json!(monitoring.then_some(5))),
        ] {
            summary[field] = value;
        }
        if let Some(holding) = holding {
            summary["linked_pull_requests"] = json!([{
                "pull_request": { "forge": "github", "host": "github.com",
                                  "repository": "acme/widget", "number": 7 },
                "source": "manual",
                "linked_at": 1,
                "watch": { "until": "checks", "holding": holding, "started_at": 1 },
            }]);
        }
        SessionListItem::Readable(Box::new(serde_json::from_value(summary).unwrap()))
    }

    #[test]
    fn a_session_only_a_pull_request_holds_is_not_interrupted() {
        for (session, interrupted) in [
            (listed(true, false, Some(true)), Interrupted::Yes),
            (listed(false, true, None), Interrupted::Yes),
            (listed(false, true, Some(false)), Interrupted::Yes),
            (listed(false, true, Some(true)), Interrupted::Perhaps),
            (listed(false, false, Some(false)), Interrupted::No),
        ] {
            assert_eq!(Interrupted::of(&session), interrupted);
        }
        let watch = |kind| WatchSummary {
            description: "waiting".into(),
            started_at: crate::protocol::SessionTimestamp(1),
            kind,
        };
        assert!(!any_ends_with_its_provider(&[watch(
            WatchKind::PullRequest
        )]));
        assert!(any_ends_with_its_provider(&[
            watch(WatchKind::PullRequest),
            watch(WatchKind::Provider)
        ]));
    }
}
