//! What a Client supplies the runtime: what only its platform can do, and
//! the carrying out of its own requests.

use shaman_client_model::attachments::ClipboardRead;
use shaman_managed_client::ManagedClient;
use tokio::sync::mpsc::UnboundedSender;

use crate::{Refusals, Whereabouts};

/// What a Client supplies the runtime, which holds it on the runtime's own
/// thread: the clipboard, opening a link, turning an image's bytes into
/// something it can draw, and the carrying out of the Client's own
/// requests.
///
/// The Client's model is not here: the runtime does not hold it. It hands
/// the Client each [`crate::Event`], the Client applies it to its model where
/// the model lives and hands back a [`crate::Reply`], and the runtime carries
/// that out. Each event handed is what wakes a Client to draw.
///
/// A Client's own requests are those of surfaces whose requests have not
/// moved to the runtime. They travel through the runtime as
/// [`crate::Ask::Own`], are carried out here with what the runtime reaches,
/// and their answers come back as [`crate::Event::Own`]; a surface that moves
/// to the model takes its requests into [`crate::RuntimeRequest`], and its
/// answers into [`crate::RuntimeEvent`], without this changing shape.
pub trait Client: Send + 'static {
    /// One of the Client's own requests.
    type Request: Send + 'static;
    /// What one of its own requests answers.
    type Answer: Send + 'static;
    /// What the Client draws an image's bytes at, such as a terminal's cell
    /// and graphics protocol, handed back beside what it made of them.
    type DrawnAt: Clone + Send + 'static;
    /// What the Client turns an image's bytes into to draw.
    type Drawable: Send + 'static;

    /// Stop private followers tied to the departing attachment.
    fn access_detached(&mut self) {}

    /// Carries out one of the Client's own requests, on the runtime's
    /// thread. It spawns what waits on a Server and answers through
    /// `context`.
    fn carry_out(&mut self, request: Self::Request, context: OwnRequestContext<'_, Self::Answer>);

    /// Sees an answer to one of its own requests before it is handed out,
    /// to let go of what it held for the request. `whereabouts` is where the
    /// Client was as its last reply carried out said, which for a Client
    /// driven by [`crate::Runtime::run`] may be behind its model: what it
    /// lets go of is by its own request, and whether the model still awaits
    /// the answer is its model's to say as it takes it, since an answer to a
    /// Client's own request is never refused.
    fn answered(&mut self, _answer: &Self::Answer, _standing: &Whereabouts) {}

    /// Reads the host clipboard for a paste, off the runtime's thread,
    /// answering through `done`.
    fn read_clipboard(&mut self, done: Box<dyn FnOnce(ClipboardRead) + Send>);

    /// Opens `target`, a link a reader followed.
    fn open_link(&mut self, target: &str);

    /// Turns an image's bytes into what the Client draws, at what `at`
    /// says. It runs on a blocking worker.
    fn drawable(at: &Self::DrawnAt, bytes: Vec<u8>) -> anyhow::Result<Self::Drawable>;

    /// Lets go of what the Client holds for the run, as it ends.
    fn shutdown(&mut self) {}
}

/// What a Client's own request is carried out with: the managed Client,
/// where the Client stood as it asked, and the way its answers come back.
pub struct OwnRequestContext<'a, A> {
    pub managed: &'a ManagedClient,
    pub whereabouts: &'a Whereabouts,
    refusals: &'a Refusals,
    answers: &'a UnboundedSender<A>,
    access_answers: &'a UnboundedSender<A>,
    server_run: Option<uuid::Uuid>,
    claimant: uuid::Uuid,
}

impl<'a, A> OwnRequestContext<'a, A> {
    pub(crate) fn new(
        managed: &'a ManagedClient,
        whereabouts: &'a Whereabouts,
        refusals: &'a Refusals,
        answers: &'a UnboundedSender<A>,
        access_answers: &'a UnboundedSender<A>,
        server_run: Option<uuid::Uuid>,
        claimant: uuid::Uuid,
    ) -> Self {
        Self {
            managed,
            whereabouts,
            refusals,
            answers,
            access_answers,
            server_run,
            claimant,
        }
    }

    /// How what a Remote refuses of the request is said, whenever it answers.
    pub fn refusals(&self) -> Refusals {
        self.refusals.clone()
    }

    pub fn claim_offer_notice(&self, id: uuid::Uuid, answer: fn(uuid::Uuid, bool) -> A)
    where
        A: Send + 'static,
    {
        crate::access::spawn_offer_notice_claim(
            self.access_commands(),
            id,
            self.claimant,
            self.access_answers(),
            answer,
        );
    }
    pub fn withdraw_offer(&self, id: uuid::Uuid, answer: fn(uuid::Uuid, Option<String>) -> A)
    where
        A: Send + 'static,
    {
        let commands = self.access_commands();
        let answers = self.access_answers();
        tokio::spawn(async move {
            let error = commands
                .withdraw_offer(id)
                .await
                .err()
                .map(|e| e.to_string());
            let _ = answers.send(answer(id, error));
        });
    }

    pub fn answer_offer(
        &self,
        id: uuid::Uuid,
        request: shaman_protocol::AnswerOfferRequest,
        answer: fn(uuid::Uuid, Option<String>) -> A,
    ) where
        A: Send + 'static,
    {
        let commands = self.access_commands();
        let answers = self.access_answers();
        tokio::spawn(async move {
            let error = commands
                .answer_offer(id, request)
                .await
                .err()
                .map(|e| e.to_string());
            let _ = answers.send(answer(id, error));
        });
    }
    /// Retry a lost claim reply as this same client, on this attachment only.
    pub fn claim_login_notice(
        &self,
        address: String,
        lapse: uuid::Uuid,
        answer: fn(String, uuid::Uuid, bool) -> A,
    ) where
        A: Send + 'static,
    {
        crate::access::spawn_relay_notice_claim(
            self.access_commands(),
            address,
            lapse,
            self.claimant,
            self.access_answers(),
            answer,
        );
    }

    /// Commands cannot cross to a newer run while the lifecycle stream catches up.
    pub fn access_commands(&self) -> shaman_managed_client::Administration {
        self.managed.attached_administration(self.server_run)
    }

    /// A private reply path for this client run and server attachment.
    /// Its receiver is retired on disconnect, even for a reconnect to
    /// the same run. Within it the typed answer identifies workflow and request.
    pub fn access_answers(&self) -> UnboundedSender<A> {
        self.access_answers.clone()
    }

    /// Where an answer to the request is sent, to be handed out as
    /// [`crate::Event::Own`].
    pub fn answers(&self) -> UnboundedSender<A> {
        self.answers.clone()
    }
}
