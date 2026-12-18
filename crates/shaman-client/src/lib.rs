//! How a Client reads one Server's work and asks things of it, whatever
//! carries its requests there.
//!
//! A [`Transport`] carries a request to one Server's work and its answer
//! back: `shaman-managed-client`'s loopback transport reaches the machine's
//! own Server turned toward an Outlook, and the [`PairingTransport`] a Remote
//! over its Pairing alone, with no Server of the reader's own. Over one, the readers follow a Session
//! ([`SessionSubscription`]), the Session catalog
//! ([`SessionCatalogSubscription`]), a Subagent tree
//! ([`SubagentTreeSubscription`]) and a stacked git action
//! ([`GitActionSubscription`]), each reconnecting on the
//! [`RecoveryBackoff`] it is given and trying again at once when its
//! transport says to ([`TryNow`]); and [`SessionCommands`] asks exactly what
//! a Peer may ask of a Serving Server.
//!
//! Nothing here learns which Server it reaches or how: finding and keeping
//! the local Server, its own event stream and its administration are
//! `shaman-managed-client`'s, over the same transport and the same decoding
//! of what a Server answers.

mod backoff;
mod git_action_stream;
mod pairing_transport;
pub mod relay_said;
mod remote_connection;
mod session_catalog_stream;
mod session_commands;
mod session_stream;
pub mod sse;
mod subagent_tree_stream;
#[cfg(any(test, feature = "test-support"))]
pub mod testing;
mod transport;

use shaman_protocol as protocol;

pub use backoff::RecoveryBackoff;
pub use git_action_stream::GitActionSubscription;
pub use pairing_transport::PairingTransport;
pub use remote_connection::Parking;
pub use session_catalog_stream::{
    SessionCatalogEvent, SessionCatalogOutcome, SessionCatalogSubscription, consume_session_catalog,
};
pub use session_commands::{
    DEFAULT_SESSION_SILENCE_TIMEOUT, NotReached, PayloadTooLarge, SessionCommandTimings,
    SessionCommands, decode_api_error, decode_api_response, decode_empty_api_response,
};
pub use session_stream::{SESSION_EVENT_CAPACITY, SessionStreamError, SessionSubscription};
pub use subagent_tree_stream::SubagentTreeSubscription;
// What the readers hand their reader — how a reader recovering a Server stands, and the events of a Session's stream
// and of a Subagent tree — is the model's input, defined beneath every reader so the model takes it without naming a
// transport (ADR-0084).
pub use shaman_client_model::events::{RecoveryStatus, SessionEvent, SubagentTreeEvent};
pub use transport::{
    BodyError, ConnectionChanges, ResponseBody, Transport, TransportResponse, TryNow, full_body,
};
