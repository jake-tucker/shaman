//! Why a Session's Provider gave no Context Breakdown, as its answer says.

/// Why a Session's Provider gave no Context Breakdown, as the overlay explains it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ContextBreakdownRefusal {
    /// The Provider attributes none of its context.
    Unsupported,
    /// The request failed, for the reason given.
    Failed(String),
}
