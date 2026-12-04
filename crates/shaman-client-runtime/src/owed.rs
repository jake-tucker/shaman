//! What a Client owes the runtime for what its model came to, once, for
//! every Client whose model is [`shaman_client_model::client::ClientModel`]
//! to ask by: a reply asks these, besides whatever else the Client asks of
//! its own.
//!
//! - What the model's entrance says an event or an act came to ([`owed`]):
//!   a Session it ended asks [`RuntimeRequest::EndSubscription`], one the
//!   reader left [`RuntimeRequest::LeaveSession`], a route whose attach was
//!   cut off with its Server [`RuntimeRequest::Attach`], the Session it
//!   stepped back to as [`opening`] it does, and what it asks of a Server
//!   [`Ask::Model`].
//! - Opening a Session asks [`opening`]; turning the Outlook asks
//!   [`turning`], with the Remotes whose catalogs the Client follows.
//! - A lifecycle event answered with no Session open asks
//!   [`after_lifecycle`]; a stream's end answered asks [`after_stream_ended`]
//!   for the Session still open.
//!
//! The TUI owes the same and asks it from its own transitions, which still
//! carry surfaces the model has not taken (ADR-0084), so it does not call
//! these; a Client driving the model's entrance does.

use std::collections::HashSet;

use shaman_client_model::entrance::{Applied, ClientTransition};
use shaman_protocol::{Outlook, SessionReference};

use crate::{Ask, Client, RuntimeRequest, Whereabouts};

/// What a reply owes for what the model's entrance said an event or an act
/// came to, in the order they are carried out.
pub fn owed<C: Client>(applied: Applied) -> Vec<Ask<C>> {
    let mut asks = Vec::new();
    if applied.ended.is_some() {
        asks.push(Ask::Runtime(RuntimeRequest::EndSubscription));
    }
    if applied.left {
        asks.push(Ask::Runtime(RuntimeRequest::LeaveSession));
    }
    if let Some(route) = applied.reattach {
        asks.push(Ask::Runtime(RuntimeRequest::Attach(route)));
    }
    if let Some(back) = applied.stepped_back {
        asks.push(if back.subagent {
            opening_subagent(back.to)
        } else {
            opening(back.to)
        });
    }
    if let Some(route) = applied.resubscribe {
        asks.push(Ask::Runtime(RuntimeRequest::Resubscribe(route)));
    }
    if applied.transition != ClientTransition::Continue {
        asks.push(Ask::Model(applied.transition));
    }
    for request in applied.file_change_diffs {
        asks.push(Ask::Runtime(RuntimeRequest::ReadFileChangeDiffs {
            session: request.session,
            activity_id: request.activity_id,
            revision: request.revision,
        }));
    }
    asks
}

/// What `model` asks of this machine's Server's updater now, each once: a rollback's Notice is claimed only where
/// `presentable`, as the Client can show it.
pub fn update_asks<C: Client>(
    model: &mut shaman_client_model::client::ClientModel,
    presentable: bool,
) -> Vec<Ask<C>> {
    model
        .update_mut()
        .take_asks(presentable)
        .into_iter()
        .map(|ask| Ask::Runtime(RuntimeRequest::Update(ask)))
        .collect()
}

/// What opening `session` owes: its attach, and its reporting Viewed.
pub fn opening<C: Client>(session: SessionReference) -> Ask<C> {
    Ask::Runtime(RuntimeRequest::ViewAndAttach(session))
}

/// What opening a Subagent's Session owes: its attach alone, since a
/// Subagent's Session is never reported Viewed.
pub fn opening_subagent<C: Client>(session: SessionReference) -> Ask<C> {
    Ask::Runtime(RuntimeRequest::Attach(session))
}

/// What turning the Outlook owes, the catalogs of `catalog_origins` kept.
pub fn turning<C: Client>(catalog_origins: HashSet<Outlook>) -> Ask<C> {
    Ask::Runtime(RuntimeRequest::TurnOutlook { catalog_origins })
}

/// What answering a lifecycle event owes where the Client is as
/// `whereabouts` says: with no Session open, nothing of a Session's stream
/// is kept.
pub fn after_lifecycle<C: Client>(whereabouts: &Whereabouts) -> Option<Ask<C>> {
    whereabouts
        .session
        .is_none()
        .then_some(Ask::Runtime(RuntimeRequest::Detach))
}

/// What answering a stream's end owes where the Client is as `whereabouts`
/// says: the stream of the Session still open, asked for again.
pub fn after_stream_ended<C: Client>(whereabouts: &Whereabouts) -> Option<Ask<C>> {
    whereabouts
        .session
        .clone()
        .map(|session| Ask::Runtime(RuntimeRequest::Subscribe(session)))
}

#[cfg(test)]
mod tests {
    use shaman_client_model::{
        attachments::ClipboardRead,
        entrance::{Applied, SteppedBack},
    };
    use shaman_protocol::{Outlook, SessionId, SessionReference};

    use super::owed;
    use crate::{Ask, Client, OwnRequestContext, RuntimeRequest};

    /// A Client supplying nothing a test here reaches.
    struct Nothing;

    impl Client for Nothing {
        type Request = ();
        type Answer = ();
        type DrawnAt = ();
        type Drawable = ();

        fn carry_out(&mut self, (): (), _: OwnRequestContext<'_, ()>) {}

        fn read_clipboard(&mut self, done: Box<dyn FnOnce(ClipboardRead) + Send>) {
            done(ClipboardRead::Empty);
        }

        fn open_link(&mut self, _: &str) {}

        fn drawable(_: &(), _: Vec<u8>) -> anyhow::Result<()> {
            Ok(())
        }
    }

    fn requests(asks: Vec<Ask<Nothing>>) -> Vec<RuntimeRequest> {
        asks.into_iter()
            .map(|ask| match ask {
                Ask::Runtime(request) => request,
                other => panic!("only the runtime is asked: {other:?}"),
            })
            .collect()
    }

    /// A remote Subagent whose Pairing ended, stepped back from: its stream
    /// ends first, then the Session stepped back to is attached — reported
    /// Viewed where it is a top-level Session, and not where it is a
    /// Subagent's own.
    #[test]
    fn stepping_back_ends_the_subagents_stream_then_attaches_where_it_stepped() {
        let ended = SessionReference::new(Outlook::Remote("studio".to_owned()), SessionId::new());
        let parent = SessionReference::new(Outlook::Local, SessionId::new());
        for (subagent, attach) in [
            (false, RuntimeRequest::ViewAndAttach(parent.clone())),
            (true, RuntimeRequest::Attach(parent.clone())),
        ] {
            let applied = Applied {
                ended: Some(ended.clone()),
                stepped_back: Some(SteppedBack {
                    to: parent.clone(),
                    subagent,
                }),
                ..Applied::default()
            };

            assert_eq!(
                requests(owed::<Nothing>(applied)),
                vec![RuntimeRequest::EndSubscription, attach]
            );
        }
    }
}
