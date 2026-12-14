//! Shared failure and ending types for Relay connections (`unstable-2`).

use shaman_relay_protocol::Side;

use super::RelayFailure;
use crate::protocol::{RelaySide, RelayUnreachable, SessionErrorCode};

/// Why a connection to a Relay could not be made.
#[derive(Debug)]
pub enum DialFailure {
    /// The Relay did not answer, saying why.
    Unreachable(String),
    /// The Relay and the Server share no version, and `behind` is the side
    /// to upgrade.
    Mismatch { behind: Side, message: String },
    /// The Relay refused the Server, saying why.
    Refused(String),
    /// The Server's identity key could not be got, as `message` says and
    /// `problem` tells, so nothing was proven to the Relay.
    IdentityUnavailable {
        message: String,
        problem: Option<Box<crate::protocol::IdentityKeyProblem>>,
    },
}

impl DialFailure {
    /// Why the Relay reads Unreachable, failing so.
    pub fn unreachable(self) -> RelayUnreachable {
        match self {
            Self::Unreachable(message)
            | Self::Refused(message)
            | Self::IdentityUnavailable { message, .. } => RelayUnreachable {
                behind: None,
                message,
            },
            Self::Mismatch { behind, message } => RelayUnreachable {
                behind: Some(match behind {
                    Side::Server => RelaySide::Server,
                    Side::Relay => RelaySide::Relay,
                }),
                message,
            },
        }
    }

    pub fn into_failure(self) -> RelayFailure {
        match self {
            Self::Unreachable(message) => {
                RelayFailure::new(SessionErrorCode::RelayUnreachable, message)
            }
            Self::Mismatch { behind, message } => RelayFailure {
                behind: Some(match behind {
                    Side::Server => RelaySide::Server,
                    Side::Relay => RelaySide::Relay,
                }),
                ..RelayFailure::new(SessionErrorCode::RelayProtocolMismatch, message)
            },
            Self::Refused(message) => RelayFailure::new(SessionErrorCode::RelayRefused, message),
            Self::IdentityUnavailable { message, problem } => RelayFailure {
                identity_problem: problem,
                ..RelayFailure::new(SessionErrorCode::RelayRefused, message)
            },
        }
    }
}

/// How a connection to a Relay ended.
#[derive(Debug, Eq, PartialEq)]
pub enum Ending {
    /// It closed.
    Closed,
    /// The Relay stopped answering while it stood open.
    Silent,
}

/// A message to a Relay that did not go: the connection failed, or the Relay
/// took in nothing within the send timeout.
#[derive(Debug)]
pub struct Unsaid;
