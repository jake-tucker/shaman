//! Which Agent made each Broker call of one Provider connection (ADR-0035).
//!
//! A native Subagent shares its parent's connection, and so its token. Claude
//! and Copilot name no Agent in a call, but both name the tool use the call is
//! of — by the same id their own stream gave it, beside the Agent whose tool
//! use it was (`docs/validation/0408-subagent-mcp-attribution.md`). So as each
//! reads its stream it says here who made each of the Broker's calls, and the
//! Broker matches a call to that by the id alone, never by when it came or what
//! it says. The stream and the call come by two channels that promise no order
//! between them, so a call waits a moment to be told of.

use std::{
    collections::VecDeque,
    fmt,
    sync::{Arc, Mutex},
    time::Duration,
};

use tokio::sync::watch;

use crate::provider::ProviderSubagentId;

/// How many calls are remembered: many more than are ever told of and not yet
/// made.
const REMEMBERED: usize = 256;

/// How long a call waits for its Provider to say who made it.
pub(crate) const PLACED_WITHIN: Duration = Duration::from_secs(2);

/// The Agent that made a call.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum CallMaker {
    /// The Session's own.
    Own,
    /// A native Subagent of its, by its Provider's identity for it.
    Subagent(ProviderSubagentId),
}

/// What one Provider connection says of who makes its Broker calls. Each clone
/// is the same.
#[derive(Clone)]
pub(crate) struct BrokerCalls(Arc<Told>);

struct Told {
    calls: Mutex<VecDeque<(String, CallMaker)>>,
    /// Moves as anything is told, and holds whether the Provider undertook to
    /// tell of every call.
    telling: watch::Sender<bool>,
}

impl Default for BrokerCalls {
    fn default() -> Self {
        Self(Arc::new(Told {
            calls: Mutex::default(),
            telling: watch::Sender::new(false),
        }))
    }
}

impl BrokerCalls {
    /// Undertakes to tell of every call the connection makes, so that one never
    /// told of is known to be nobody's that can be named.
    pub(crate) fn undertake(&self) {
        self.0.telling.send_replace(true);
    }

    /// Whether the Provider undertook to.
    pub(super) fn is_undertaken(&self) -> bool {
        *self.0.telling.borrow()
    }

    /// Says that `maker` made the call that is the tool use `id`. What was said
    /// first of one stands.
    pub(crate) fn made(&self, id: &str, maker: CallMaker) {
        let mut calls = self
            .0
            .calls
            .lock()
            .expect("the Broker calls told of are not poisoned");
        if calls.iter().any(|(told, _)| told == id) {
            return;
        }
        if calls.len() == REMEMBERED {
            calls.pop_front();
        }
        calls.push_back((id.to_owned(), maker));
        drop(calls);
        self.0.telling.send_modify(|_| {});
    }

    fn maker(&self, id: &str) -> Option<CallMaker> {
        self.0
            .calls
            .lock()
            .expect("the Broker calls told of are not poisoned")
            .iter()
            .find(|(told, _)| told == id)
            .map(|(_, maker)| maker.clone())
    }

    /// Who made the call that is the tool use `id`, once that is told; nothing
    /// where it is not within `within`.
    pub(super) async fn maker_within(&self, id: &str, within: Duration) -> Option<CallMaker> {
        let mut telling = self.0.telling.subscribe();
        tokio::time::timeout(within, async {
            loop {
                telling.mark_unchanged();
                if let Some(maker) = self.maker(id) {
                    return Some(maker);
                }
                telling.changed().await.ok()?;
            }
        })
        .await
        .ok()
        .flatten()
    }
}

impl fmt::Debug for BrokerCalls {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("BrokerCalls")
            .finish_non_exhaustive()
    }
}

/// The same connection's, whatever was said of it since.
impl PartialEq for BrokerCalls {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for BrokerCalls {}

#[cfg(test)]
mod tests {
    use super::*;

    fn scout() -> CallMaker {
        CallMaker::Subagent(ProviderSubagentId::new("scout"))
    }

    /// Whichever comes first, the call or word of it.
    #[tokio::test]
    async fn a_call_is_known_by_its_id_whenever_it_is_told_of() {
        let calls = BrokerCalls::default();
        calls.made("before", scout());
        let within = Duration::from_secs(30);
        assert_eq!(calls.maker_within("before", within).await, Some(scout()));
        let (found, ()) = tokio::join!(calls.maker_within("after", within), async {
            tokio::task::yield_now().await;
            calls.made("another", CallMaker::Own);
            calls.made("after", scout());
        });
        assert_eq!(found, Some(scout()));
    }

    #[tokio::test]
    async fn a_call_never_told_of_is_nobodys_and_what_is_told_first_stands() {
        let calls = BrokerCalls::default();
        calls.made("one", scout());
        calls.made("one", CallMaker::Own);
        let within = Duration::from_millis(5);
        assert_eq!(calls.maker_within("one", within).await, Some(scout()));
        assert_eq!(calls.maker_within("two", within).await, None);
        for call in 0..REMEMBERED {
            calls.made(&format!("call-{call}"), CallMaker::Own);
        }
        assert_eq!(calls.maker_within("one", within).await, None);
    }
}
