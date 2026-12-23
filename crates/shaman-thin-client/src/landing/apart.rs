//! A Landing leaving a Remote that it and the phone can no longer work together
//! across, as every Client's does (ADR-0129): nothing can begin there, and the
//! reader may not know why. Its window says so once, naming the side to update,
//! and where a Session begins now. The Remote stays the one last chosen.

use std::sync::Weak;

use crate::{Inner, beginning::LANDING_DRAFT, window::Window};

impl Inner {
    /// Moves `window`'s Landing off the Remote it stands at where one side is
    /// too old for the other and there is one held that the phone can speak
    /// with, saying so in that window.
    pub(crate) fn leave_one_apart(&self, window: &Window) {
        let Some(stands) = self.landings.standing(&window.landing) else {
            return;
        };
        let Some(behind) = self.listing.behind(&stands.fingerprint) else {
            return;
        };
        let speaks = |remote: &str| self.listing.speaks(remote);
        let Some(next) = self
            .landings
            .send_on(&window.landing, &stands.fingerprint, speaks)
        else {
            return;
        };
        self.drafts.written_for(LANDING_DRAFT, next, window.id);
        if let Some(begins_in) = Self::begins_in(window) {
            window
                .notices
                .say(behind.landing_left(&stands.remote, &begins_in));
        }
    }
}

/// Has `window`'s Landing leave each Remote the phone can no longer speak
/// with as that is heard, and as it comes to stand at one, for as long as the
/// window lives.
pub(crate) async fn follow(inner: Weak<Inner>, window: Weak<Window>) {
    let Some((mut moved, mut stood)) = inner
        .upgrade()
        .zip(window.upgrade())
        .map(|(inner, window)| (inner.listing.moved(), window.landing.moved()))
    else {
        return;
    };
    loop {
        moved.borrow_and_update();
        stood.borrow_and_update();
        {
            let Some((inner, window)) = inner.upgrade().zip(window.upgrade()) else {
                return;
            };
            inner.leave_one_apart(&window);
        }
        let changed = tokio::select! {
            changed = moved.changed() => changed,
            changed = stood.changed() => changed,
        };
        if changed.is_err() {
            return;
        }
    }
}
