//! Handing each Agent Message that stops being written over to have its
//! pictures read, and saying on it what became of them (ADR-0086).
//!
//! Every Message stops being written by a commit, whatever completed it: its
//! Provider, the Turn settling around it, an interrupt, or a restart finding
//! it left streaming. So the store watches its own commits, and hands over
//! an Agent's Message, a Subagent's in the Subagent's own Session, with
//! where the Session stood as it did. Nobody's but an Agent's is handed
//! over, so a path written in a Prompt is never read.

use anyhow::anyhow;
use tokio::sync::mpsc;

use crate::pictures::StoppedMessage;
use crate::protocol::{MessageId, MessagePicture, MessageRole, SessionChange, SessionId};

use super::{SessionStore, SessionStoreState};

/// Where the Messages that stopped being written go: held until the
/// picture reader follows the store, which a Server's start asks once its
/// store is built, so a Message a restart settled before then is read too.
pub(super) enum StoppedMessages {
    Held(Vec<StoppedMessage>),
    Followed(mpsc::UnboundedSender<StoppedMessage>),
}

impl Default for StoppedMessages {
    fn default() -> Self {
        Self::Held(Vec::new())
    }
}

impl SessionStore {
    /// Hands every Agent Message that stops being written from here on to
    /// `stopped`, after any that stopped before.
    pub(crate) fn read_message_pictures_through(
        &self,
        stopped: mpsc::UnboundedSender<StoppedMessage>,
    ) {
        let mut state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        if let StoppedMessages::Held(held) = std::mem::take(&mut state.stopped_messages) {
            for message in held {
                let _ = stopped.send(message);
            }
        }
        state.stopped_messages = StoppedMessages::Followed(stopped);
    }

    /// Says on `message_id` what became of each picture it names, as one
    /// change the Server derived, leaving when the Session last moved alone.
    pub(crate) fn keep_message_pictures(
        &self,
        session_id: SessionId,
        message_id: MessageId,
        pictures: Vec<MessagePicture>,
    ) -> anyhow::Result<()> {
        let mut state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        if state.is_deferred(session_id) {
            return Err(anyhow!(
                "the Session's history was set aside before its Message's Pictures were read"
            ));
        }
        let record = state
            .sessions
            .get_mut(&session_id)
            .ok_or_else(|| anyhow!("Session does not exist on this server instance"))?;
        record.commit_derived(
            &self.storage,
            session_id,
            vec![SessionChange::MessagePicturesRead {
                message_id,
                pictures,
            }],
        )?;
        Ok(())
    }
}

impl SessionStoreState {
    /// Hands over each Agent Message `changes`, just committed to
    /// `session_id`, stopped writing.
    pub(super) fn follow_stopped_messages(
        &mut self,
        session_id: SessionId,
        changes: &[SessionChange],
    ) {
        let Some(record) = self.sessions.get(&session_id) else {
            return;
        };
        let snapshot = &record.snapshot;
        let stopped = changes
            .iter()
            .filter_map(|change| match change {
                SessionChange::MessageCompleted { message_id } => snapshot
                    .messages
                    .iter()
                    .find(|message| message.id == *message_id),
                _ => None,
            })
            .filter(|message| message.role == MessageRole::Agent && !message.content.is_empty())
            .map(|message| StoppedMessage {
                session_id,
                message_id: message.id,
                content: message.content.clone(),
                execution_directory: snapshot.session.execution_directory.path.clone(),
                worktree_root: snapshot
                    .session
                    .checkout
                    .as_ref()
                    .map(|checkout| checkout.root.clone()),
            })
            .collect::<Vec<_>>();
        for message in stopped {
            match &mut self.stopped_messages {
                StoppedMessages::Held(held) => held.push(message),
                StoppedMessages::Followed(sender) => {
                    let _ = sender.send(message);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{Message, MessageStatus, TranscriptItem};
    use crate::storage::{RestoredSessions, StorageRepository, StorageWriter};

    fn message(turn_id: crate::protocol::TurnId, role: MessageRole, content: &str) -> Message {
        Message {
            id: MessageId::new(),
            turn_id,
            role,
            status: MessageStatus::Streaming,
            content: content.to_owned(),
            model: None,
            references: Vec::new(),
            skill_invocations: Vec::new(),
            attachments: Vec::new(),
            pictures: Vec::new(),
            truncated: false,
            author: None,
        }
    }

    /// A restart settles the Turn a stop left open, completing the Agent's
    /// Message it was writing before any reader follows the store; that
    /// Message is held, and handed over once one does, with where its
    /// Session stood.
    #[tokio::test]
    async fn a_message_a_restart_settles_is_held_until_the_picture_reader_follows() {
        let directory = tempfile::tempdir().unwrap();
        let repository = StorageRepository::open(directory.path()).await.unwrap();
        let mut root = super::super::restoration_tests::persisted(directory.path(), None);
        let open = super::super::restoration_tests::turn(40, None, Some(1));
        let open_id = open.id;
        root.snapshot.turns = vec![open];
        root.snapshot.session.status = crate::protocol::SessionStatus::Active;
        let writing = message(
            open_id,
            MessageRole::Agent,
            "Here: ![chart](docs/chart.png)",
        );
        let writing_id = writing.id;
        root.snapshot.messages = vec![writing];
        root.snapshot.transcript = vec![TranscriptItem::Message {
            message_id: writing_id,
        }];
        let root_id = root.snapshot.session.id;
        let execution_directory = root.snapshot.session.execution_directory.path.clone();
        let (writer, sink) = StorageWriter::spawn(repository);
        let store = SessionStore::new(
            RestoredSessions {
                readable: vec![root],
                ..Default::default()
            },
            sink,
            Vec::new(),
            Default::default(),
        );
        let restored = store.subscribe(root_id).unwrap().snapshot;
        assert_eq!(restored.messages[0].status, MessageStatus::Completed);

        let (stopped, mut stops) = mpsc::unbounded_channel();
        store.read_message_pictures_through(stopped);
        assert_eq!(
            stops
                .try_recv()
                .expect("the settled Message is handed over"),
            StoppedMessage {
                session_id: root_id,
                message_id: writing_id,
                content: "Here: ![chart](docs/chart.png)".to_owned(),
                execution_directory,
                worktree_root: None,
            }
        );
        assert!(stops.try_recv().is_err(), "it is handed over once");
        writer.shutdown().await.unwrap();
    }
}
