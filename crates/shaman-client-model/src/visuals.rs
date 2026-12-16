//! On-demand still preview fetches for published session visuals (`#1223`,
//! `#1225`): request handles, opaque byte wrappers, and reader-facing failure
//! kinds shared across clients.

use std::{fmt, sync::Arc};

/// Identifies one in-flight fetch of a published visual's still preview so an
/// answer from a superseded run or closed viewer is dropped cleanly.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct VisualStillRequest(u64);

impl VisualStillRequest {
    pub const fn numbered(number: u64) -> Self {
        Self(number)
    }

    pub const fn number(self) -> u64 {
        self.0
    }
}

/// Fetched still preview bytes for a published visual.
#[derive(Clone, Eq, PartialEq)]
pub struct VisualStillBytes(pub Arc<[u8]>);

impl fmt::Debug for VisualStillBytes {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "VisualStillBytes({} bytes)", self.0.len())
    }
}

/// Why a published visual's still preview could not be fetched.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum VisualStillFailure {
    /// The visual or its Session no longer exists on the owning Server.
    NotFound,
    /// The Server refused the request (for example, lacking read capability or
    /// too old to serve visuals).
    Refused(String),
    /// The owning Server could not be reached or did not answer.
    Unanswered,
}

impl VisualStillFailure {
    /// Concise reader-facing explanation shown beside the visual's text
    /// alternative when the still cannot be displayed.
    pub fn message(&self) -> &str {
        match self {
            Self::NotFound => "This visual is no longer available on its server.",
            Self::Refused(message) if !message.is_empty() => message.as_str(),
            Self::Refused(_) => "Could not load visual preview.",
            Self::Unanswered => "Could not reach the server to load this visual preview.",
        }
    }
}
