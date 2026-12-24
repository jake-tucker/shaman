//! Pictures: images an Agent's work brought into a Session, kept by the
//! Server where an Attachment's bytes are kept, bound to the Session and
//! gone with it, and handed to a Client by id over the route that hands over
//! an Attachment. No route reads a file by path.
//!
//! A Tool Call's Pictures, kept as it settles (ADR-0088), are read in
//! [`tool_calls`], under the same [`allowance`] a Message's are. The rest of
//! this is a Message's Picture (ADR-0086). As an Agent's Message stops being
//! written, whatever Provider wrote it and however its Turn settled, the
//! Session store hands it here: the Message is read as CommonMark for the
//! names it gives pictures ([`names`]), each name is read where the Session
//! stood then ([`places`]), each file once ([`files`]), and what became of
//! each name is said on the Message by one change. Nothing is read again.
//!
//! How much is read:
//!
//! - The first [`MAX_PICTURES`](allowance::MAX_PICTURES) names. Images are
//!   taken first, in the order written, and every image counts, kept or not;
//!   then the links and code spans, in the order written, each counting only
//!   where it is kept. An image past them is too many; a link or a code span
//!   past them is not read.
//! - [`MAX_PICTURE_BYTES_TOGETHER`](allowance::MAX_PICTURE_BYTES_TOGETHER) of
//!   Pictures together, the same bytes counted once. A Picture past what is
//!   left is too large, and a later one that fits is still kept.
//! - One Message's files are given [`PICTURE_FILE_READING`] together,
//!   injectable as `ServerTimings::picture_file_reading`. An image not
//!   read by then could not be read. A Tool Call's files are given as long.
//!   Every file read for a picture, a Message's or a Tool Call's, is read by
//!   one [`PictureFileReads`] the Server holds.
//! - [`MESSAGE_PICTURE_READINGS_AT_ONCE`] Messages are read at once, and
//!   [`TOOL_CALL_PICTURE_READINGS_AT_ONCE`] Tool Calls' files, each reading
//!   its files one after another, each read on a thread of its own so that
//!   no read, however long it is held, holds up the runtime or the process's
//!   exit. A Message waits its turn; a Tool Call waits its turn within its
//!   own time. A read still running when its Message's or its Tool Call's
//!   time is out is left to finish where it stands, and the Log is told. At
//!   most [`MAX_PICTURE_READS_AT_ONCE`] reads run at once, stuck or not,
//!   which reads only ever reach while one is left running past its time;
//!   while that many do, no new read begins, a picture that would have been
//!   read could not be, and the Log is told once each time they fill.
//!
//! An image not kept says why, an image naming another user's home or a
//! file on another host among them, which could not be read. A link or a
//! code span that yields no Picture, for whatever reason, says nothing, and
//! neither does a name of no file: an address on the web, another scheme,
//! or a name with no directory.

mod allowance;
#[cfg(test)]
pub(crate) mod captures;
mod files;
mod names;
mod places;
mod tool_calls;

use std::{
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
        MessageId, MessagePicture, PictureNaming, PictureNotKept, PictureOutcome, SessionId,
    },
    sessions::SessionStore,
};

use allowance::{Allowance, Taken};
pub(crate) use places::Places;
pub use tool_calls::ToolCallPictures;

/// How long one Message's files, or one Tool Call's, are given together.
pub(crate) const PICTURE_FILE_READING: Duration = Duration::from_secs(5);

/// How many Messages have their pictures read at once.
pub(crate) const MESSAGE_PICTURE_READINGS_AT_ONCE: usize = 4;

/// How many Tool Calls have the files their pictures are named by read at
/// once.
pub(crate) const TOOL_CALL_PICTURE_READINGS_AT_ONCE: usize = 4;

/// The most reads running on their own threads at once, stuck past their
/// time or not, so a mount gone quiet holds at most this many threads however
/// many Messages and Tool Calls name it. As many as Messages and Tool Calls
/// read at once, each reading one file at a time, so reads reach it only
/// while one is left running past its time, and a read refused for want of
/// room is refused for reads that are stuck.
pub(crate) const MAX_PICTURE_READS_AT_ONCE: usize =
    MESSAGE_PICTURE_READINGS_AT_ONCE + TOOL_CALL_PICTURE_READINGS_AT_ONCE;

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

/// Where the pictures a Message names or a Tool Call returned are read and
/// kept: each file one is named by, by the Server's [`PictureFileReads`], and
/// their bytes, where an Attachment's are kept. One for the Server.
#[derive(Clone)]
pub(crate) struct PictureKeeper {
    attachments: AttachmentStore,
    reads: PictureFileReads,
}

impl PictureKeeper {
    /// Keeping pictures in `attachments`, giving each Message's files, or
    /// each Tool Call's, `within`.
    pub(crate) fn new(attachments: AttachmentStore, within: Duration) -> Self {
        Self {
            attachments,
            reads: PictureFileReads::new(within),
        }
    }
}

/// How the Server reads the files pictures are named by: how long one
/// Message's files, or one Tool Call's, are given together, how many of each
/// are read at once, and the threads every such read runs on, so however
/// many Messages and Tool Calls name a mount gone quiet, at most
/// [`MAX_PICTURE_READS_AT_ONCE`] threads are held on it. One for the Server,
/// shared by every reading.
#[derive(Clone, Debug)]
pub(crate) struct PictureFileReads {
    within: Duration,
    threads: ReadThreads,
    messages: Arc<Semaphore>,
    tool_calls: Arc<Semaphore>,
}

impl PictureFileReads {
    /// Reads giving each Message's files, or each Tool Call's, `within`.
    pub(crate) fn new(within: Duration) -> Self {
        Self {
            within,
            threads: ReadThreads::new(MAX_PICTURE_READS_AT_ONCE),
            messages: Arc::new(Semaphore::new(MESSAGE_PICTURE_READINGS_AT_ONCE)),
            tool_calls: Arc::new(Semaphore::new(TOOL_CALL_PICTURE_READINGS_AT_ONCE)),
        }
    }

    /// What says the files read from now on are out of time.
    fn time_out(&self) -> impl Future<Output = ()> + use<> {
        time_out_after(self.within)
    }
}

/// Reads the pictures of every Agent Message the Session store says has
/// stopped being written, keeps them, and says on the Message what became
/// of each.
pub(crate) struct MessagePictureReader {
    sessions: SessionStore,
    keeper: PictureKeeper,
    home: Option<PathBuf>,
}

impl MessagePictureReader {
    pub(crate) fn new(
        sessions: SessionStore,
        keeper: PictureKeeper,
        home: Option<PathBuf>,
    ) -> Self {
        Self {
            sessions,
            keeper,
            home,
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
        let reads = &self.keeper.reads;
        let Ok(_reading) = reads.messages.acquire().await else {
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
            reads.time_out(),
            &reads.threads,
            files::read_first,
        )
        .await;
        let pictures = keep(&self.keeper.attachments, read).await;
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
                "as many reads of a picture's file are running as may be, held past the time \
                 their Message or Tool Call was given; no other begins until one finishes, and \
                 each picture that would have been read until then could not be"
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

/// One Message's reading of its files, or one Tool Call's: each read on a
/// thread of its own, until the time it was given is out, and none after.
struct FileReading<'a, T> {
    time_out: std::pin::Pin<&'a mut T>,
    timed_out: bool,
    threads: &'a ReadThreads,
}

impl<'a, T: Future<Output = ()>> FileReading<'a, T> {
    /// A reading whose time is out once `time_out` says so, its reads taking
    /// room among `threads`.
    fn new(time_out: std::pin::Pin<&'a mut T>, threads: &'a ReadThreads) -> Self {
        Self {
            time_out,
            timed_out: false,
            threads,
        }
    }

    /// Waits for `turn`, within the time given: `None` where it ran out
    /// first, and then nothing more is read.
    async fn wait_for<X>(&mut self, turn: impl Future<Output = X>) -> Option<X> {
        if self.timed_out {
            return None;
        }
        tokio::select! {
            biased;
            () = self.time_out.as_mut() => {
                self.timed_out = true;
                None
            }
            turned = turn => Some(turned),
        }
    }

    /// Reads `candidates` with `read`, which could not be read once the time
    /// given is out.
    async fn read<R>(
        &mut self,
        candidates: Vec<PathBuf>,
        read: R,
    ) -> Result<files::ReadPicture, PictureNotKept>
    where
        R: Fn(&[PathBuf]) -> Result<files::ReadPicture, PictureNotKept> + Send + 'static,
    {
        if self.timed_out || is_out(self.time_out.as_mut()) {
            self.timed_out = true;
            return Err(PictureNotKept::Unreadable);
        }
        match read_on_its_own_thread(candidates, read, self.time_out.as_mut(), self.threads).await {
            Some(outcome) => outcome,
            None => {
                self.timed_out = true;
                Err(PictureNotKept::Unreadable)
            }
        }
    }
}

/// Reads `candidates` with `read` on a thread of its own, holding room among
/// `reads` until it finishes, until `time_out` says the Message's time is
/// out, a Message's or a Tool Call's; `None` where the time ran out first,
/// and the read is then left to finish where it stands. Could not be read
/// where there is no room.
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
                "a read of a picture's file is left running past the time its Message or \
                 Tool Call was given"
            );
            None
        }
        outcome = answered => Some(outcome.unwrap_or(Err(PictureNotKept::Unreadable))),
    }
}

/// What says a Message's or a Tool Call's time is out, `within` of now: at
/// once where that is no time at all, as a timer would not until its driver
/// next turns.
fn time_out_after(within: Duration) -> impl Future<Output = ()> {
    let deadline = tokio::time::Instant::now() + within;
    async move {
        if tokio::time::Instant::now() < deadline {
            tokio::time::sleep_until(deadline).await;
        }
    }
}

/// Whether `time_out` says a Message's or a Tool Call's time is already out,
/// asked without waiting on it.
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
    let time_out = std::pin::pin!(time_out);
    let mut reading = FileReading::new(time_out, reads);
    let mut message = ReadMessage::default();
    let mut allowance = Allowance::default();
    for named in names::names(content) {
        let candidates = match places::reading(&named.name, places) {
            places::Reading::From(candidates) => Some(candidates),
            places::Reading::Refused => None,
            places::Reading::NoFile => continue,
        };
        let image = named.named_as == PictureNaming::Image;
        let outcome = match candidates {
            _ if allowance.is_full() => Err(PictureNotKept::TooMany),
            None => Err(PictureNotKept::Unreadable),
            Some(candidates) => reading.read(candidates, read.clone()).await,
        };
        let outcome = outcome.and_then(|picture| {
            let descriptor = picture.descriptor.clone();
            if allowance.take(&descriptor)? == Taken::New {
                message.kept.push(picture);
            }
            Ok(descriptor)
        });
        match outcome {
            Ok(descriptor) => {
                allowance.count();
                message.entries.push(MessagePicture::new(
                    named.name,
                    named.named_as,
                    PictureOutcome::kept(descriptor),
                ));
            }
            Err(reason) if image => {
                allowance.count();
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
    let unstored = allowance::store(
        attachments,
        kept.into_iter()
            .map(|picture| (picture.descriptor, picture.bytes)),
        "a Message's",
    )
    .await;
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
