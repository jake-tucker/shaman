//! What the line directly above a Session's composer says of the Session at a
//! moment on the Session clock, and the next moment that changes of its own
//! accord.
//!
//! Model logic lives in [`shaman_client_model::context`] (ADR-0084) so both the
//! TUI and the desktop app share identical countdowns, lapse penalty floors,
//! and wakeup scheduling.

pub(super) use shaman_client_model::context::{
    PromptCacheLine as ComposerTopLine, PromptCacheReading as ComposerTop,
};
