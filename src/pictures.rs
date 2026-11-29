//! Pictures: images an Agent's work brought into a Session, kept by the
//! Server where an Attachment's bytes are kept, bound to the Session and
//! gone with it, and handed to a Client by id over the route that hands over
//! an Attachment. No route reads a file by path.
//!
//! A Tool Call's Pictures, kept as it settles (ADR-0088), are read in
//! [`tool_calls`]. The rest of this is a Message's Picture (ADR-0086). As an Agent's Message stops being
//! written, whatever Provider wrote it and however its Turn settled, the
//! Session store hands it here: the Message is read as CommonMark for the
//! names it gives pictures ([`names`]), each name is read where the Session
//! stood then ([`places`]), each file once ([`files`]), and what became of
//! each name is said on the Message by one change. Nothing is read again.
//!
//! How much is read:
//!
//! - The first [`MAX_MESSAGE_PICTURE_NAMES`] names. Images are taken first,
//!   in the order written, and every image counts, kept or not; then the
//!   links and code spans, in the order written, each counting only where it
//!   is kept. An image past them is too many; a link or a code span past
//!   them is not read.
//! - [`MAX_MESSAGE_PICTURE_BYTES`] of Pictures together, the same bytes
//!   counted once. A Picture past what is left is too large, and a later one
//!   that fits is still kept.
//! - One Message's files are given [`MESSAGE_PICTURE_READING`] together,
//!   injectable as `ServerTimings::message_picture_reading`. An image not
//!   read by then could not be read.
//! - [`MESSAGE_PICTURE_READINGS_AT_ONCE`] Messages are read at once, each
//!   reading its files one after another, each read on a thread of its own
//!   so that no read, however long it is held, holds up the runtime or the
//!   process's exit. A read still running when its Message's time is out is
//!   left to finish where it stands, and the Log is told. At most
//!   [`MAX_PICTURE_READS_AT_ONCE`] reads run at once, stuck or not; while
//!   that many do, no new read begins, an image that would have been read
//!   could not be, and the Log is told once each time they fill.
//!
//! An image not kept says why, an image naming another user's home or a
//! file on another host among them, which could not be read. A link or a
//! code span that yields no Picture, for whatever reason, says nothing, and
//! neither does a name of no file: an address on the web, another scheme,
//! or a name with no directory.

#[cfg(test)]
pub(crate) mod captures;
mod files;
mod names;
mod places;
mod tool_calls;

use std::{
    collections::HashMap,
    future::Future,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};

use tokio::sync::{Semaphore, mpsc, oneshot};

use crate::{
    attachments::AttachmentStore,
    protocol::{
        AttachmentId, MessageId, MessagePicture, PictureNaming, PictureNotKept, PictureOutcome,
        SessionId,
    },
    sessions::SessionStore,
};

pub(crate) use places::Places;
pub use tool_calls::ToolCallPictures;

/// The most names of one Message that are read.
pub(crate) const MAX_MESSAGE_PICTURE_NAMES: usize = 16;

/// The most bytes one Message's Pictures keep together: two of the largest.
pub(crate) const MAX_MESSAGE_PICTURE_BYTES: usize = 20 * 1024 * 1024;

/// How long one Message's files are given together.
pub(crate) const MESSAGE_PICTURE_READING: Duration = Duration::from_secs(5);

/// How many Messages have their pictures read at once.
pub(crate) const MESSAGE_PICTURE_READINGS_AT_ONCE: usize = 4;

/// The most reads running on their own threads at once, stuck past their
/// Message's time or not, so a mount gone quiet holds at most this many
/// threads however many Messages name it. Twice as many as Messages are read
/// at once, each reading one file at a time, so as many reads stuck as that
/// still leave each Message read at once its own.
pub(crate) const MAX_PICTURE_READS_AT_ONCE: usize = 2 * MESSAGE_PICTURE_READINGS_AT_ONCE;

/// An Agent's Message that has just stopped being written, as the Session
/// store hands it over to have its pictures read.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct StoppedMessage {
    pub(crate) session_id: SessionId,
    pub(crate) message_id: MessageId,
    pub(crate) content: String,
    /// Where the Session stood as it stopped, without the Server's home,
    /// which the reader knows.
    pub(crate) execution_directory: PathBuf,
    pub(crate) worktree_root: Option<PathBuf>,
}

/// Reads the pictures of every Agent Message the Session store says has
/// stopped being written, keeps them, and says on the Message what became
/// of each.
pub(crate) struct MessagePictureReader {
    sessions: SessionStore,
    attachments: AttachmentStore,
    home: Option<PathBuf>,
    within: Duration,
    at_once: Arc<Semaphore>,
    reads: ReadThreads,
}

impl MessagePictureReader {
    pub(crate) fn new(
        sessions: SessionStore,
        attachments: AttachmentStore,
        home: Option<PathBuf>,
        within: Duration,
    ) -> Self {
        Self {
            sessions,
            attachments,
            home,
            within,
            at_once: Arc::new(Semaphore::new(MESSAGE_PICTURE_READINGS_AT_ONCE)),
            reads: ReadThreads::new(MAX_PICTURE_READS_AT_ONCE),
        }
    }

    /// Follows the Session store from now on, each Message read on a task of
    /// its own, beginning with any that stopped before this was asked.
    pub(crate) fn spawn(self) -> tokio::task::JoinHandle<()> {
        let (stopped, mut stops) = mpsc::unbounded_channel();
        self.sessions.read_message_pictures_through(stopped);
        let reader = Arc::new(self);
        tokio::spawn(async move {
            while let Some(message) = stops.recv().await {
                let reader = reader.clone();
                tokio::spawn(async move { reader.read(message).await });
            }
        })
    }

    async fn read(&self, message: StoppedMessage) {
        let Ok(_reading) = self.at_once.acquire().await else {
            return;
        };
        let places = Places {
            home: self.home.clone(),
            execution_directory: message.execution_directory,
            worktree_root: message.worktree_root,
        };
        let read = read_message(
            &message.content,
            &places,
            time_out_after(self.within),
            &self.reads,
            files::read_first,
        )
        .await;
        let pictures = keep(&self.attachments, read).await;
        if pictures.is_empty() {
            return;
        }
        if let Err(error) =
            self.sessions
                .keep_message_pictures(message.session_id, message.message_id, pictures)
        {
            tracing::warn!(
                session_id = %message.session_id,
                message_id = %message.message_id,
                "a Message's Pictures were read and could not be said on it: {error:#}"
            );
        }
    }
}

/// The reads running on their own threads, and how many may be at once.
#[derive(Clone, Debug)]
struct ReadThreads {
    limit: usize,
    running: Arc<AtomicUsize>,
    /// Whether a read was refused for want of room since there was last
    /// room, so the Log is told once each time the reads fill.
    full: Arc<AtomicBool>,
}

impl ReadThreads {
    fn new(limit: usize) -> Self {
        Self {
            limit,
            running: Arc::default(),
            full: Arc::default(),
        }
    }

    /// Takes room for one more read, where there is any.
    fn begin(&self) -> bool {
        let began = self
            .running
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |running| {
                (running < self.limit).then_some(running + 1)
            })
            .is_ok();
        if !began && !self.full.swap(true, Ordering::SeqCst) {
            tracing::warn!(
                reads = self.limit,
                "as many reads of a Message's pictures are running as may be, held past their \
                 Messages' time; no other begins until one finishes, and each image that would \
                 have been read until then could not be"
            );
        }
        began
    }

    /// Gives back the room a finished read took.
    fn finish(&self) {
        let before = self.running.fetch_sub(1, Ordering::SeqCst);
        if before <= self.limit {
            self.full.store(false, Ordering::SeqCst);
        }
    }

    #[cfg(test)]
    fn running(&self) -> usize {
        self.running.load(Ordering::SeqCst)
    }
}

/// Reads `candidates` with `read` on a thread of its own, holding room among
/// `reads` until it finishes, until `time_out` says the Message's time is
/// out; `None` where the time ran out first, and the read is then left to
/// finish where it stands. Could not be read where there is no room.
async fn read_on_its_own_thread<R>(
    candidates: Vec<PathBuf>,
    read: R,
    time_out: std::pin::Pin<&mut impl Future<Output = ()>>,
    reads: &ReadThreads,
) -> Option<Result<files::ReadPicture, PictureNotKept>>
where
    R: Fn(&[PathBuf]) -> Result<files::ReadPicture, PictureNotKept> + Send + 'static,
{
    if !reads.begin() {
        return Some(Err(PictureNotKept::Unreadable));
    }
    let (answer, answered) = oneshot::channel();
    let spawned = {
        let reads = reads.clone();
        std::thread::Builder::new()
            .name("shaman-picture-read".to_owned())
            .spawn(move || {
                let outcome = read(&candidates);
                reads.finish();
                let _ = answer.send(outcome);
            })
    };
    if spawned.is_err() {
        reads.finish();
        return Some(Err(PictureNotKept::Unreadable));
    }
    tokio::select! {
        // A read answering as the time runs out is past its time.
        biased;
        () = time_out => {
            tracing::warn!(
                running = reads.running.load(Ordering::SeqCst),
                "a read of a Message's picture is left running past the Message's time"
            );
            None
        }
        outcome = answered => Some(outcome.unwrap_or(Err(PictureNotKept::Unreadable))),
    }
}

/// What says a Message's time is out, `within` of now: at once where that
/// is no time at all, as a timer would not until its driver next turns.
fn time_out_after(within: Duration) -> impl Future<Output = ()> {
    let deadline = tokio::time::Instant::now() + within;
    async move {
        if tokio::time::Instant::now() < deadline {
            tokio::time::sleep_until(deadline).await;
        }
    }
}

/// Whether `time_out` says a Message's time is already out, asked without
/// waiting on it.
fn is_out(time_out: std::pin::Pin<&mut impl Future<Output = ()>>) -> bool {
    use futures_util::FutureExt;
    time_out.now_or_never().is_some()
}

/// What reading one Message's names came to: an entry for each name that
/// says anything, and the bytes of each distinct Picture its entries keep,
/// not yet stored.
#[derive(Debug, Default)]
struct ReadMessage {
    entries: Vec<MessagePicture>,
    kept: Vec<files::ReadPicture>,
}

/// Reads the names `content` gives pictures from `places`, each with `read`,
/// until `time_out` says the Message's time is out, under the limits on one
/// Message, each read taking room among `reads`.
async fn read_message<R>(
    content: &str,
    places: &Places,
    time_out: impl Future<Output = ()>,
    reads: &ReadThreads,
    read: R,
) -> ReadMessage
where
    R: Fn(&[PathBuf]) -> Result<files::ReadPicture, PictureNotKept> + Clone + Send + 'static,
{
    let mut time_out = std::pin::pin!(time_out);
    let mut timed_out = false;
    let mut message = ReadMessage::default();
    let mut counted = 0;
    let mut kept_bytes = 0;
    let mut kept_at = HashMap::<AttachmentId, usize>::new();
    for named in names::names(content) {
        let candidates = match places::reading(&named.name, places) {
            places::Reading::From(candidates) => Some(candidates),
            places::Reading::Refused => None,
            places::Reading::NoFile => continue,
        };
        let image = named.named_as == PictureNaming::Image;
        let outcome = match candidates {
            _ if counted >= MAX_MESSAGE_PICTURE_NAMES => Err(PictureNotKept::TooMany),
            None => Err(PictureNotKept::Unreadable),
            Some(_) if timed_out || is_out(time_out.as_mut()) => {
                timed_out = true;
                Err(PictureNotKept::Unreadable)
            }
            Some(candidates) => {
                read_on_its_own_thread(candidates, read.clone(), time_out.as_mut(), reads)
                    .await
                    .unwrap_or_else(|| {
                        timed_out = true;
                        Err(PictureNotKept::Unreadable)
                    })
            }
        };
        let outcome = outcome.and_then(|picture| {
            let id = picture.descriptor.id.clone();
            if kept_at.contains_key(&id) {
                return Ok(picture.descriptor);
            }
            let length = picture.bytes.len();
            if kept_bytes + length > MAX_MESSAGE_PICTURE_BYTES {
                return Err(PictureNotKept::TooLarge);
            }
            kept_bytes += length;
            kept_at.insert(id, message.kept.len());
            let descriptor = picture.descriptor.clone();
            message.kept.push(picture);
            Ok(descriptor)
        });
        match outcome {
            Ok(descriptor) => {
                counted += 1;
                message.entries.push(MessagePicture::new(
                    named.name,
                    named.named_as,
                    PictureOutcome::kept(descriptor),
                ));
            }
            Err(reason) if image => {
                counted += 1;
                message.entries.push(MessagePicture::new(
                    named.name,
                    named.named_as,
                    PictureOutcome::not_kept(reason),
                ));
            }
            Err(_) => {}
        }
    }
    message
}

/// Stores each Picture `read` keeps, once, and answers its entries: an
/// image whose bytes could not be stored could not be read, and a link or a
/// code span whose bytes could not be stored has no entry.
async fn keep(attachments: &AttachmentStore, read: ReadMessage) -> Vec<MessagePicture> {
    let ReadMessage { entries, kept } = read;
    let mut unstored = std::collections::HashSet::new();
    for picture in kept {
        let id = picture.descriptor.id.clone();
        if let Err(error) = attachments
            .keep_picture(picture.descriptor, picture.bytes)
            .await
        {
            tracing::warn!(picture_id = %id, "a Message's Picture could not be stored: {error}");
            unstored.insert(id);
        }
    }
    entries
        .into_iter()
        .filter_map(|entry| match entry.kept() {
            Some(kept) if unstored.contains(&kept.id) => (entry.named_as() == PictureNaming::Image)
                .then(|| {
                    MessagePicture::new(
                        entry.name(),
                        entry.named_as(),
                        PictureOutcome::not_kept(PictureNotKept::Unreadable),
                    )
                }),
            _ => Some(entry),
        })
        .collect()
}

#[cfg(test)]
pub(crate) mod tests;
