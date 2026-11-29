//! The run: what the process's start hands its client over to once the Server has answered and its Settings have
//! arrived. It is `shaman-client-runtime`'s [`Runtime`], on the start's own thread, driving the model the window holds
//! in Rune's state: each event crosses to the window once, by `AppHandle::update`, as a [`StartEvent::Handed`], and
//! every reply the window's model makes comes back through the one [`Replier`] the run hands it first, as
//! [`StartEvent::Running`]. What the runtime asks the app for that only a platform can do is [`Desktop`]'s.
//!
//! Two things the Server says leave the window with no Server to draw from, and the run is where they arrive once
//! attached: a Manual stop and a Server of another release. The run ends at either, saying so as the start does, and
//! lets go of its client with it, which then neither starts the Server again nor replaces it.
//!
//! Like the start, it names no Rune type.

use shaman_client_model::attachments::ClipboardRead;
use shaman_client_model::events::ManagedEvent;
use shaman_client_runtime::{
    Client, Event, OwnRequestContext, Runtime, RuntimeEvent, RuntimeTimings, Whereabouts,
};
use shaman_managed_client::ManagedClient;

use crate::start::{Cause, Land, StartEvent, StartFailure};

/// What the desktop app supplies the runtime. The window asks it for nothing yet that only a platform can do: it
/// pastes text through Rune, asks no picture's bytes and follows no link, so the runtime never calls on it but to
/// carry out the app's own requests, of which there are none, and each answer here is what a Client that asked
/// nothing gives. The composer's pictures, the Transcript's links and the thumbnails come with the surfaces that
/// ask for them, and name the app's OS services (`os`) through the window as they do.
#[derive(Debug, Default)]
pub struct Desktop;

impl Client for Desktop {
    type Request = ();
    type Answer = ();
    type DrawnAt = ();
    type Drawable = ();

    fn carry_out(&mut self, (): (), _context: OwnRequestContext<'_, ()>) {}

    fn read_clipboard(&mut self, done: Box<dyn FnOnce(ClipboardRead) + Send>) {
        done(ClipboardRead::Empty);
    }

    fn open_link(&mut self, _target: &str) {}

    fn drawable((): &(), _bytes: Vec<u8>) -> anyhow::Result<()> {
        Ok(())
    }
}

/// An event the runtime hands the window, with the ticket its answer names.
pub type Handed = shaman_client_runtime::Handed<Desktop>;

/// Where the window's model sends every reply it makes.
pub type Replier = shaman_client_runtime::Replier<Desktop>;

/// One thing the window asks the runtime to carry out.
pub type Ask = shaman_client_runtime::Ask<Desktop>;

/// Runs the runtime over `client` until the window ends it, a Manual stop or a Server of another release ends it,
/// or it fails, landing each event with `land`.
pub(crate) async fn run(client: ManagedClient, timings: RuntimeTimings, land: Land) {
    let (replier, replies) = shaman_client_runtime::replies();
    let runtime = Runtime::new(client, Desktop, Whereabouts::default(), timings);
    land(StartEvent::Running(replier));
    let hand = |handed: Handed| match ends_the_start(&handed.event) {
        Some(ended) => {
            land(ended);
            false
        }
        None => {
            land(StartEvent::Handed(Box::new(handed)));
            true
        }
    };
    if let Err(error) = runtime.run(hand, replies).await {
        // The managed client stopped, or the open Session's stream failed in a way no recovery mends.
        land(StartEvent::Failed(StartFailure::of_run(&error)));
    }
}

/// What ends the start once attached, where `event` is one of the two that leave the window with no Server to draw
/// from: as [`crate::start`] says them before the Server's Settings arrive.
fn ends_the_start(event: &Event<Desktop>) -> Option<StartEvent> {
    match event {
        // The only stop a client is told of: a replacement is followed to the Server that replaces it, and one whose
        // wire matches is attached to as after any restart.
        Event::Runtime(RuntimeEvent::Lifecycle(ManagedEvent::ServerShutdown(_))) => {
            Some(StartEvent::Stopped)
        }
        Event::Runtime(RuntimeEvent::Lifecycle(ManagedEvent::AnotherRelease(release))) => {
            Some(StartEvent::AnotherRelease(*release))
        }
        _ => None,
    }
}

impl StartFailure {
    /// A run that failed for `error` once attached: nothing the window has words of its own for, so it keeps what
    /// the runtime said.
    fn of_run(error: &anyhow::Error) -> StartFailure {
        StartFailure {
            cause: Cause::Unexplained,
            error: Some(format!("{error:#}")),
            log: None,
            log_tail: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use shaman_managed_client::RecoveryStatus;
    use shaman_protocol::{ServerShutdown, ShutdownReason};

    use super::*;
    use crate::testing::RELEASES;

    fn lifecycle(event: ManagedEvent) -> Event<Desktop> {
        Event::Runtime(RuntimeEvent::Lifecycle(event))
    }

    #[test]
    fn a_manual_stop_once_attached_ends_the_start_as_stopped() {
        let stop = ManagedEvent::ServerShutdown(ServerShutdown {
            instance_id: uuid::Uuid::nil(),
            reason: ShutdownReason::Manual,
        });
        assert!(matches!(
            ends_the_start(&lifecycle(stop)),
            Some(StartEvent::Stopped)
        ));
    }

    #[test]
    fn a_server_of_another_release_once_attached_ends_the_start_saying_which() {
        for release in RELEASES {
            let met = ends_the_start(&lifecycle(ManagedEvent::AnotherRelease(release)));
            assert!(
                matches!(met, Some(StartEvent::AnotherRelease(r)) if r == release),
                "{met:?}"
            );
        }
    }

    #[test]
    fn a_server_recovering_once_attached_is_the_models_to_take() {
        let recovering = ManagedEvent::Recovering(RecoveryStatus {
            attempt: 1,
            retry_in: std::time::Duration::ZERO,
            unreachable: None,
        });
        assert!(ends_the_start(&lifecycle(recovering)).is_none());
        assert!(ends_the_start(&lifecycle(ManagedEvent::Connecting)).is_none());
    }
}
