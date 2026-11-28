//! What the app asks of its operating system, each through a small interface of the app's own.
//!
//! A headless test cannot reach what an OS does with a request, so each service the app calls is a trait here with
//! the one implementation that calls Rune or the OS, and a recording stand-in a test hands the app in its place and
//! then asks what was requested of it. What the OS then does is for a person to check. The single-instance claim is
//! the first; posting and withdrawing a Notification, a file dropped in, the App icon handed to Rune, revealing a file
//! and opening a link follow it here as the app reaches them.
//!
//! A recording stand-in is compiled where the scenes are, into debug and test builds and never into a release, so a
//! scene whose handlers reach a service can be handed one as a test is.

/// Holding this process as the only one of the app on its Channel.
pub(crate) trait InstanceClaim {
    /// Claims `id` for this process before any window opens. A later launch with the same id is handed to the first,
    /// which brings its window forward.
    fn claim(&mut self, id: &str) -> Claim;
}

/// What claiming the app's id came to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Claim {
    /// This is the first process with the id, or the first could not be reached: open a window.
    First,
    /// Another process holds the id and has been handed this launch: open no window.
    HeldElsewhere,
}

/// The claim as Rune makes it: a per-user named pipe on Windows, and a per-user socket (and the session bus) on Linux,
/// over which a later launch reaches the first. A process started from its bundle on macOS is held to one by the OS,
/// and Rune only says yes; one started outside a bundle claims a socket as Linux does.
pub(crate) struct RuneInstance;

impl InstanceClaim for RuneInstance {
    fn claim(&mut self, id: &str) -> Claim {
        if rune::single_instance(id) {
            Claim::First
        } else {
            Claim::HeldElsewhere
        }
    }
}

/// A stand-in that records every id it was asked to claim and answers as it was told to.
#[cfg(any(debug_assertions, test))]
#[cfg_attr(
    not(test),
    allow(
        dead_code,
        reason = "no scene reaches the claim; only tests hand it in"
    )
)]
pub(crate) struct RecordingInstance {
    pub(crate) answer: Claim,
    pub(crate) claimed: Vec<String>,
}

#[cfg(any(debug_assertions, test))]
#[cfg_attr(
    not(test),
    allow(
        dead_code,
        reason = "no scene reaches the claim; only tests hand it in"
    )
)]
impl RecordingInstance {
    pub(crate) fn answering(answer: Claim) -> Self {
        Self {
            answer,
            claimed: Vec::new(),
        }
    }
}

#[cfg(any(debug_assertions, test))]
impl InstanceClaim for RecordingInstance {
    fn claim(&mut self, id: &str) -> Claim {
        self.claimed.push(id.to_owned());
        self.answer
    }
}
