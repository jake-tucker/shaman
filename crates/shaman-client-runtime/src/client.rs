//! What a Client supplies the runtime: what only its platform can do, and
//! the carrying out of its own requests.

use std::future::Future;

use shaman_client_model::attachments::ClipboardRead;
use shaman_managed_client::ManagedClient;
use tokio::sync::mpsc::UnboundedSender;

use crate::{Event, Reply, Standing};

/// What a Client supplies the runtime, which holds it on the runtime's own
/// thread: the clipboard, opening a link, turning an image's bytes into
/// something it can draw, and the carrying out of the Client's own
/// requests.
///
/// The Client's model is not here: the runtime does not hold it. It hands
/// the Client each [`Event`], the Client applies it to its model where the
/// model lives and hands back a [`Reply`], and the runtime carries that out.
/// Each event handed is what wakes a Client to draw.
///
/// A Client's own requests are those of surfaces whose requests have not
/// moved to the runtime. They travel through the runtime as
/// [`crate::Ask::Own`], are carried out here with what the runtime reaches,
/// and their answers come back as [`Event::Own`]; a surface that moves to
/// the model takes its requests into [`crate::RuntimeRequest`], and its
/// answers into [`crate::RuntimeEvent`], without this changing shape.
pub trait Client: Send + 'static {
    /// One of the Client's own requests.
    type Request: Send + 'static;
    /// What one of its own requests answers.
    type Answer: Send + 'static;
    /// How the Client asks for a picture of an Attachment: what it draws it
    /// at, handed back beside the picture.
    type PictureAsk: Send + 'static;
    /// What the Client draws an Attachment as.
    type Picture: Send + 'static;

    /// Carries out one of the Client's own requests, on the runtime's
    /// thread. It spawns what waits on a Server and answers through
    /// `reach`.
    fn carry_out(&mut self, request: Self::Request, reach: Reach<'_, Self::Answer>);

    /// Sees an answer to one of its own requests before it is handed out,
    /// to let go of what it held for the request.
    fn answered(&mut self, _answer: &Self::Answer, _standing: &Standing) {}

    /// Reads the host clipboard for a paste, off the runtime's thread,
    /// answering through `done`.
    fn read_clipboard(&mut self, done: Box<dyn FnOnce(ClipboardRead) + Send>);

    /// Opens `target`, a link a reader followed.
    fn open_link(&mut self, target: &str);

    /// Makes what the Client draws an image as from its bytes, as `ask`
    /// says. It runs on a blocking worker.
    fn picture(ask: &Self::PictureAsk, bytes: Vec<u8>) -> anyhow::Result<Self::Picture>;

    /// Lets go of what the Client holds for the run, as it ends.
    fn shutdown(&mut self) {}
}

/// What a Client's own request is carried out with: the managed Client,
/// where the Client stood as it asked, and the way its answers come back.
pub struct Reach<'a, A> {
    pub managed: &'a ManagedClient,
    pub standing: &'a Standing,
    answers: &'a UnboundedSender<A>,
}

impl<'a, A> Reach<'a, A> {
    pub(crate) fn new(
        managed: &'a ManagedClient,
        standing: &'a Standing,
        answers: &'a UnboundedSender<A>,
    ) -> Self {
        Self {
            managed,
            standing,
            answers,
        }
    }

    /// Where an answer to the request is sent, to be handed out as
    /// [`Event::Own`].
    pub fn answers(&self) -> UnboundedSender<A> {
        self.answers.clone()
    }
}

/// Where a Client's model lives, for a Client driven by [`crate::Runtime::run`]:
/// a window whose model lives on its own thread, or a test's.
pub trait Holder<C: Client> {
    /// Applies `event` to the model where it lives, and answers what to
    /// carry out, or `None` to end the run.
    fn apply(&mut self, event: Event<C>) -> impl Future<Output = Option<Reply<C>>> + Send;
}
