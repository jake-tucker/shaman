//! Which Agent made each Broker call of one Provider connection (ADR-0035).
//!
//! A native Subagent shares its parent's connection, and so its token. Claude
//! and Copilot name no Agent in a call, but both name the tool use the call is
//! of — by the same id their own stream gave it, beside the Agent whose tool
//! use it was (`docs/validation/0408-subagent-mcp-attribution.md`). So as each
//! reads its stream it says here who made each of the Broker's calls, and the
//! Broker matches a call to that by the id alone, never by when it came or what
//! it says. The stream and the call come by two channels that promise no order
//! between them, so a call may come before anything says a native Subagent even
//! began: one that names a tool use is its parent's only once the stream has
//! said so. Until then it waits a moment to be told of, and one never told of is
//! answered as a native Subagent's is, the least either may have. The parent's
//! own are told of as they are read off the wire ([`BrokerCalls::made`]), so one
//! waits on nothing else its Session is doing.
//!
//! Neither key a call is named under is Shaman's to rely on. A harness may
//! never have sent it, or stop, and then nothing tells a native Subagent's call
//! from its parent's: while one is at work every such call is answered as a
//! native Subagent's is, and otherwise it is the Session's own.

use std::{
    collections::VecDeque,
    fmt,
    sync::{Arc, Mutex, OnceLock},
    time::{Duration, Instant},
};

use tokio::sync::watch;

use crate::provider::{AttributedProviderEvent, ProviderEvent, ProviderSubagentId};

/// How many calls are remembered: many more than are ever told of and not yet
/// made.
const REMEMBERED: usize = 256;

/// How long a call that names its tool use waits for its Provider to say who
/// made it. The stream says so within milliseconds of the call, mostly before.
pub(crate) const PLACED_WITHIN: Duration = Duration::from_secs(2);

/// The Agent that made a call.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum CallMaker {
    /// The Session's own.
    Own,
    /// A native Subagent of its, by its Provider's identity for it.
    Subagent(ProviderSubagentId),
}

/// A harness that names the tool use each of its calls is, and not the Agent.
#[derive(Debug, Eq, PartialEq)]
pub(crate) struct Harness {
    /// As its user knows it.
    pub(crate) name: &'static str,
    /// What to do about one that names none, put after "have the user ".
    pub(crate) remedy: &'static str,
}

impl Harness {
    /// Says in the Log, once for each harness, that it named no tool use: every
    /// call of its Agents is then answered as a native Subagent's while one is
    /// at work.
    pub(super) fn named_none(&self) {
        static SAID: Mutex<Vec<&'static str>> = Mutex::new(Vec::new());
        let mut said = SAID
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if said.contains(&self.name) {
            return;
        }
        said.push(self.name);
        tracing::warn!(
            "{} names no tool use in what it asks of the Broker, so none of its Agents' calls can \
             be told from their native Subagents': while one is at work, each is answered as \
             though it were one's. docs/validation/0408-subagent-mcp-attribution.md says how to \
             look at what it sends.",
            self.name
        );
    }
}

/// What one Provider connection says of who makes its Broker calls. Each clone
/// is the same.
#[derive(Clone)]
pub(crate) struct BrokerCalls(Arc<Told>);

/// A call told of.
struct Call {
    id: String,
    maker: CallMaker,
    /// Whether the call itself has come. It is made once, so another that names
    /// the same tool use is none its harness made.
    came: bool,
}

/// What is known of a tool use a call names.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum Known {
    /// Who made it.
    MadeBy(CallMaker),
    /// Its call came before, and who made that.
    Came(CallMaker),
    /// Nothing yet.
    Untold,
}

struct Told {
    calls: Mutex<VecDeque<Call>>,
    /// The native Subagents last begun, and when.
    begun: Mutex<VecDeque<(ProviderSubagentId, Instant)>>,
    /// Whose the connection is, once it undertook to tell of every call.
    harness: OnceLock<&'static Harness>,
    /// Moves as a call is told of.
    telling: watch::Sender<()>,
}

impl Default for BrokerCalls {
    fn default() -> Self {
        Self(Arc::new(Told {
            calls: Mutex::default(),
            begun: Mutex::default(),
            harness: OnceLock::new(),
            telling: watch::Sender::new(()),
        }))
    }
}

impl BrokerCalls {
    /// Undertakes, for `harness`, to tell of every call the connection makes, so
    /// that one never told of is known to be nobody's that can be named.
    pub(crate) fn undertake(&self, harness: &'static Harness) {
        let _ = self.0.harness.set(harness);
    }

    /// The harness the connection's Provider undertook it for, where it did.
    pub(super) fn undertaken(&self) -> Option<&'static Harness> {
        self.0.harness.get().copied()
    }

    /// Takes note of what `events` say has begun: a native Subagent is at work
    /// from then, though its Session is yet to be.
    pub(crate) fn heard(&self, events: &[AttributedProviderEvent]) {
        for event in events {
            if let ProviderEvent::SubagentStarted { subagent_id, .. } = &event.event {
                let mut begun = self.0.begun.lock().expect("what has begun is not poisoned");
                if begun.len() == REMEMBERED {
                    begun.pop_front();
                }
                begun.push_back((subagent_id.clone(), Instant::now()));
            }
        }
    }

    /// Whether a native Subagent begun no longer than `within` ago is not yet
    /// `known`.
    pub(super) fn has_one_yet_to_be_known(
        &self,
        within: Duration,
        known: impl Fn(&ProviderSubagentId) -> bool,
    ) -> bool {
        let mut begun = self.0.begun.lock().expect("what has begun is not poisoned");
        begun.retain(|(subagent, at)| at.elapsed() <= within && !known(subagent));
        !begun.is_empty()
    }

    /// Says that `maker` made the call that is the tool use `id`. What was said
    /// first of one stands, but that a native Subagent's is nobody else's.
    pub(crate) fn made(&self, id: &str, maker: CallMaker) {
        let mut calls = self.0.calls.lock().expect("what is told is not poisoned");
        match calls.iter_mut().find(|call| call.id == id) {
            Some(call) => {
                if call.maker == CallMaker::Own {
                    call.maker = maker;
                }
            }
            None => {
                if calls.len() == REMEMBERED {
                    // One still to come is owed its maker, as where an Approval
                    // holds it while others go by.
                    let spent = calls.iter().position(|call| call.came);
                    calls.remove(spent.unwrap_or(0));
                }
                calls.push_back(Call {
                    id: id.to_owned(),
                    maker,
                    came: false,
                });
            }
        }
        drop(calls);
        self.0.telling.send_replace(());
    }

    /// Takes the call that is the tool use `id` as come, answering who made it
    /// where that is told: to the first that names it alone.
    pub(super) fn take(&self, id: &str) -> Known {
        let mut calls = self.0.calls.lock().expect("what is told is not poisoned");
        match calls.iter_mut().find(|call| call.id == id) {
            None => Known::Untold,
            Some(call) if call.came => Known::Came(call.maker.clone()),
            Some(call) => {
                call.came = true;
                Known::MadeBy(call.maker.clone())
            }
        }
    }

    /// Who was said to make the call that is the tool use `id`.
    #[cfg(test)]
    pub(crate) fn made_by(&self, id: &str) -> Option<CallMaker> {
        let calls = self.0.calls.lock().expect("what is told is not poisoned");
        let call = calls.iter().find(|call| call.id == id);
        call.map(|call| call.maker.clone())
    }

    /// [`Self::take`], once the call is told of or `within` has passed.
    pub(super) async fn take_within(&self, id: &str, within: Duration) -> Known {
        let mut telling = self.0.telling.subscribe();
        let mut waiting = false;
        tokio::time::timeout(within, async {
            loop {
                telling.mark_unchanged();
                match self.take(id) {
                    Known::Untold => {}
                    known => return known,
                }
                if !std::mem::replace(&mut waiting, true) {
                    tracing::debug!(tool_use = id, "a Broker call waits to be told whose it is");
                }
                if telling.changed().await.is_err() {
                    return Known::Untold;
                }
            }
        })
        .await
        .unwrap_or(Known::Untold)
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
        let scouts = Known::MadeBy(scout());
        calls.made("before", scout());
        let within = Duration::from_secs(30);
        assert_eq!(calls.take_within("before", within).await, scouts);
        let (found, ()) = tokio::join!(calls.take_within("after", within), async {
            tokio::task::yield_now().await;
            calls.made("another", CallMaker::Own);
            calls.made("after", scout());
        });
        assert_eq!(found, scouts);
    }

    /// A tool use is called once: whoever names it again is nobody's that its
    /// harness told of, however often it is told of after.
    #[tokio::test]
    async fn a_call_is_taken_once() {
        let calls = BrokerCalls::default();
        calls.made("one", CallMaker::Own);
        assert_eq!(calls.take("one"), Known::MadeBy(CallMaker::Own));
        calls.made("one", CallMaker::Own);
        let came = Known::Came(CallMaker::Own);
        assert_eq!(calls.take("one"), came);
        let at_once = calls.take_within("one", Duration::from_secs(30)).await;
        assert_eq!(at_once, came);
    }

    #[tokio::test]
    async fn a_native_subagents_call_is_nobody_elses_and_one_untold_is_nobodys() {
        let calls = BrokerCalls::default();
        for told in [[scout(), CallMaker::Own], [CallMaker::Own, scout()]] {
            let id = format!("{told:?}");
            for maker in told {
                calls.made(&id, maker);
            }
            assert_eq!(calls.take(&id), Known::MadeBy(scout()));
        }
        let within = Duration::from_millis(5);
        assert_eq!(calls.take_within("untold", within).await, Known::Untold);
        calls.made("one", scout());
        for call in 0..REMEMBERED {
            calls.made(&format!("call-{call}"), CallMaker::Own);
        }
        assert_eq!(calls.take("one"), Known::Untold);
    }

    /// As where an Approval holds a call while a native Subagent makes its own.
    #[test]
    fn a_call_still_to_come_outlasts_any_number_that_came() {
        let calls = BrokerCalls::default();
        calls.made("held", CallMaker::Own);
        for call in 0..2 * REMEMBERED {
            let id = format!("call-{call}");
            calls.made(&id, scout());
            assert_eq!(calls.take(&id), Known::MadeBy(scout()));
        }
        assert_eq!(calls.take("held"), Known::MadeBy(CallMaker::Own));
    }

    /// A native Subagent its Provider has just said began is at work before its
    /// Session is, and one never to have a Session not for long.
    #[test]
    fn a_native_subagent_just_begun_is_at_work_until_it_is_known() {
        let calls = BrokerCalls::default();
        let within = Duration::from_secs(60);
        assert!(!calls.has_one_yet_to_be_known(within, |_| false));
        let began = ProviderEvent::SubagentStarted {
            subagent_id: ProviderSubagentId::new("scout"),
            name: "Scout".to_owned(),
            description: String::new(),
            delegation: None,
        };
        calls.heard(&[began.clone().into()]);
        assert!(calls.has_one_yet_to_be_known(within, |_| false));
        assert!(!calls.has_one_yet_to_be_known(within, |_| true));
        calls.heard(&[began.into()]);
        assert!(!calls.has_one_yet_to_be_known(Duration::ZERO, |_| false));
    }
}
