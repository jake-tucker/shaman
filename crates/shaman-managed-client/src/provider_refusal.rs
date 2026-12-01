//! Why the Client's own Server refused a request of its Provider routes, by
//! the kind of refusal its HTTP status says it is. Those routes answer every
//! refusal with a Session error whose code alone cannot tell a request that
//! was malformed from one naming nothing, one in conflict with what the
//! Server is doing, or one the ACP Registry failed: the status tells them
//! apart, so a settings surface says which, and offers what fits.

use std::fmt;

use serde::de::DeserializeOwned;
use shaman_client::{TransportResponse, decode_api_error, decode_api_response};

use crate::protocol::SessionError;

/// The kind of refusal a Provider route answered.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ProviderRefusalKind {
    /// What was sent may not be: an ID no ACP provider may take, or a
    /// definition that could not start one on that machine (400).
    Invalid,
    /// What was named is not there: nothing installed or defined by hand
    /// under that ID, or nothing the ACP Registry offers by it (404).
    NotFound,
    /// What was asked conflicts with what the Server has or is doing: an
    /// install, update or uninstall of the same ID under way, the Provider
    /// installed already, a channel not available, a Session on it Working,
    /// or Shaman's settings that cannot be edited (409). It may be asked
    /// again once that is settled.
    Conflict,
    /// The ACP Registry could not be reached, or what it offers could not be
    /// installed (502).
    AcpRegistry,
    /// Shaman itself failed it, by any other status.
    Failed,
}

impl ProviderRefusalKind {
    /// The kind a Provider route's HTTP `status` says.
    pub fn of_status(status: u16) -> Self {
        match status {
            400 => Self::Invalid,
            404 => Self::NotFound,
            409 => Self::Conflict,
            502 => Self::AcpRegistry,
            _ => Self::Failed,
        }
    }
}

/// A Provider route's refusal: its kind, the status it was answered with, and
/// what the Server said of it. It reads as what the Server said.
#[derive(Debug)]
pub struct ProviderRefusal {
    pub kind: ProviderRefusalKind,
    pub status: u16,
    error: anyhow::Error,
}

impl ProviderRefusal {
    /// The Session error the Server answered, where it answered one.
    pub fn session_error(&self) -> Option<&SessionError> {
        self.error.downcast_ref()
    }
}

impl fmt::Display for ProviderRefusal {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        if formatter.alternate() {
            write!(formatter, "{:#}", self.error)
        } else {
            write!(formatter, "{}", self.error)
        }
    }
}

impl std::error::Error for ProviderRefusal {}

/// The JSON of a `T` a Provider route answered, or its [`ProviderRefusal`].
pub(crate) async fn decode_provider_response<T: DeserializeOwned>(
    response: TransportResponse,
    operation: &str,
) -> anyhow::Result<T> {
    if response.status().is_success() {
        return decode_api_response(response, operation).await;
    }
    Err(refusal(response, operation).await)
}

/// Whether a Provider route answering nothing took what was asked, or its
/// [`ProviderRefusal`].
pub(crate) async fn decode_empty_provider_response(
    response: TransportResponse,
    operation: &str,
) -> anyhow::Result<()> {
    if response.status().is_success() {
        return Ok(());
    }
    Err(refusal(response, operation).await)
}

async fn refusal(response: TransportResponse, operation: &str) -> anyhow::Error {
    let status = response.status().as_u16();
    anyhow::Error::new(ProviderRefusal {
        kind: ProviderRefusalKind::of_status(status),
        status,
        error: decode_api_error(response, operation).await,
    })
}

#[cfg(test)]
mod tests {
    use super::ProviderRefusalKind;

    #[test]
    fn a_refusal_is_of_the_kind_its_status_says() {
        for (status, kind) in [
            (400, ProviderRefusalKind::Invalid),
            (404, ProviderRefusalKind::NotFound),
            (409, ProviderRefusalKind::Conflict),
            (502, ProviderRefusalKind::AcpRegistry),
            (500, ProviderRefusalKind::Failed),
        ] {
            assert_eq!(ProviderRefusalKind::of_status(status), kind, "{status}");
        }
    }
}
