//! Beginning a Session where the Landing stands: the Landing a phone shows
//! as a screen pushed from the listing, and the Provisional Session a first
//! Prompt turns it into.
//!
//! The Landing names where a Session begun now begins, the Workspace it stands
//! in on its Remote, and whether send is offered there: not while it stands in
//! none, or is still finding one, and not while that Remote is Unreachable,
//! when the composer takes a draft and nothing begins. Where the phone holds
//! more than one Remote it also offers to begin on another
//! ([`LandingRemotes`]). Its composer keeps a draft of its own. Where its
//! Server names the Agent a Session would get and its Model Catalog is in
//! hand, the Landing stands a model selector ([`crate::models`]) by which
//! another is chosen; otherwise it shows what the Server says, and the Session
//! is left to it.
//!
//! Sending begins the Session on that Workspace's main Worktree, under an
//! identity the core chose, and opens it at once as the Provisional Session:
//! the Prompt as a bubble, its first line as the Title, and a bar reading
//! "Starting" with no elapsed time and no Stop, until the Server answers with
//! the Session it made, which replaces it in place. The beginning goes on
//! whatever becomes of the screen, so the Session appears in the listing
//! however soon it is left.
//!
//! The Server answers a repeat of the same creation — the same Session id
//! and the same Prompt id — with the Session it made, so a creation whose
//! answer was lost is asked again; and whatever else becomes of one, the
//! Server is asked whether it holds the Session after all, and the screen
//! turns into it where it does. One whose answer never came stands as having
//! maybe begun, the screen watching for the Session meanwhile, and is never
//! said to have been refused. A refusal stands as a row where the work would
//! be, with "Try again", and a Prompt written instead replaces the refused
//! one; where the Session turns out to have begun with the first, the one
//! written instead goes back to the composer, saying so. Leaving either
//! discards it and keeps its text as the Landing's draft, the Landing saying
//! where the Session may have begun all the same.

use std::path::PathBuf;

use shaman_client_model::remote_access::RemoteAccess;
use shaman_protocol::{
    AgentSelection, CheckoutKind, CheckoutRevision, CheckoutSummary, CreateSessionRequest,
    ExecutionDirectory, ExecutionDirectoryStatus, Health, InitialPrompt, ModelOptionKind,
    ModelOptionValue, NewSessionAgent, PreparationId, PreparationPrompt, PrepareCheckoutRequest,
    ProviderId, RepositoryLocation, ResolvedWorkspace, SessionId, SessionSnapshot,
    SourceControlAvailability, SourceControlCapability, Workspace,
};

use crate::{
    behind::Behind,
    landing::Stands,
    listing::Answered,
    models::{self, Choosing, ModelSelector, Offer, Waits, as_allowed},
    providers::{Named, Providers},
};

/// The key the Landing's own draft is kept under, which no Session's
/// reference can be.
pub(crate) const LANDING_DRAFT: &str = "new-session";

/// What the Landing's navigation bar reads.
const TITLE: &str = "New session";

/// What the empty composer of the Landing says.
const PLACEHOLDER: &str = "Message";

/// The Landing: the screen a Session is begun from, as a phone pushes it from
/// the listing, whole on every change.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct Landing {
    /// What the navigation bar reads: "New session".
    pub title: String,
    /// Where it will begin, beneath the title: the Workspace it stands in,
    /// preceded by its Remote where the phone holds more than one and
    /// `remotes` does not say it; empty where that says nothing.
    pub place: String,
    /// Which Remote it will begin on, and the others it may: only where there
    /// is another to choose, or it stands on one the phone cannot speak with.
    pub remotes: Option<LandingRemotes>,
    /// The Workspace it will begin in, as the middle of the screen names it,
    /// where it stands in one.
    pub workspace: Option<LandingWorkspace>,
    /// Said while it is finding a Workspace on the Remote it came to: nothing
    /// begins until it has.
    pub finding: Option<String>,
    /// Said where it stands in no Workspace and none was found, asking for
    /// one.
    pub asks: Option<String>,
    /// The offer to begin in another Workspace, of any Remote, which pushes
    /// the Workspace Picker; none while the phone holds no Remote.
    pub elsewhere: Option<String>,
    /// The Worktree it will begin on, where its Workspace is a Repository
    /// a new Worktree can be made in: the main one, or a new one. Not kept;
    /// the screen starts on the main one every time.
    pub worktree: Option<WorktreeChoice>,
    /// Said where its Workspace is a bare Repository, which has no main
    /// Worktree to begin on: send is not offered.
    pub working_copy: Option<String>,
    /// The model selector, by which the Agent a Session begun here gets is
    /// chosen: where its Server names one or offers the one last chosen, lets
    /// this phone begin a Session, and its Model Catalog is in hand. It opens
    /// on the Agent last chosen on any Landing, where its Server offers that.
    pub models: Option<ModelSelector>,
    /// The Agent a Session begun here would get, shown and not chosen, where
    /// no selector stands, as its Server's health last said: "Agent
    /// unavailable" where it says none, and none where it has yet to say, is
    /// too old to, or can't be asked now.
    pub agent: Option<String>,
    /// Said where the Agent last chosen is what a Session would begin with and
    /// it is not known yet whether the Remote offers it: send is not offered,
    /// rather than beginning with another in silence.
    pub waits: Option<LandingWaits>,
    /// The glyph leading `agent`, its Provider's: a Native Provider's own,
    /// or the plug every ACP Provider shares. None where that Provider has
    /// none, which Swift leads with a sparkle.
    pub provider_glyph: Option<String>,
    /// Said above the composer while its Remote is Unreachable,
    /// or it and the phone can no longer work together, naming the side to
    /// update: the composer takes a draft and nothing begins.
    pub unreachable: Option<String>,
    /// Said beneath the composer where a Session begun from here may have
    /// begun though its Server never answered, its Prompt back in the field.
    pub note: Option<String>,
    /// What its Remote lets this phone do least of, as a quiet tag beside
    /// where it begins: "read-only", "routine limit". None where Sessions
    /// there may be worked with to no limit.
    pub tag: Option<String>,
    /// Why no Session may begin here, where the Remote does not let this
    /// phone begin one: it stands in the composer's place, and what the
    /// composer held is kept.
    pub withheld: Option<String>,
    /// What the empty composer says.
    pub placeholder: String,
    /// Whether send is offered: only where it stands in a Workspace, its
    /// Remote answers and works with the phone, and which Agent a Session
    /// would begin with is known.
    pub can_send: bool,
    /// The key the composer's draft is kept under, as Swift hands it back to
    /// read and write the draft.
    pub draft: String,
}

/// Why nothing begins with the Agent last chosen yet, and the way past it.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct LandingWaits {
    pub words: String,
    /// Whether the Models could not be read, rather than being still to come.
    pub failed: bool,
    /// The offer to begin with the Server's own instead, where the Models
    /// could not be read and no tile chooses it.
    pub own: Option<String>,
}

/// The two Worktrees a Session begun from the Landing may begin on, as the
/// screen offers them, the first chosen as it opens.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct WorktreeChoice {
    /// The main Worktree, by its Checkout State: "On main", "On detached
    /// 1a2b3c4d".
    pub main: String,
    /// "In a new worktree", which the Server makes before the Session begins.
    pub new: String,
}

/// The Workspace a Session begun from the Landing begins in, as the middle
/// of the screen names it.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct LandingWorkspace {
    /// Which Workspace it is, by its Remote and its identity there, so Swift
    /// tells one from another however they are named.
    pub id: String,
    /// The glyph of its Icon, where it has one this build knows.
    pub glyph: Option<String>,
    pub name: String,
    /// Its Description, where it has one.
    pub description: Option<String>,
}

/// The Remotes the Landing may be moved among, as the control that says which
/// it stands on lists them.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct LandingRemotes {
    /// What the control reads: "On desk", or that one is to be chosen.
    pub words: String,
    /// What the control chooses, as it is spoken before `value`.
    pub label: String,
    /// The Remote it stands on, as it is spoken.
    pub value: String,
    /// Said beneath `words` while the Remote chosen is asked whether it speaks
    /// with this phone: a Session begun meanwhile begins where `words` says.
    pub asking: Option<String>,
    /// Each Remote, in the order the sheet of Servers lists them.
    pub remotes: Vec<LandingRemote>,
}

/// One Remote the Landing may be moved to.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct LandingRemote {
    /// The Remote, as the core is handed it back to choose it.
    pub remote: String,
    pub name: String,
    /// Said beside it where a Session begun there meets something: that it is
    /// Unreachable, the side to update, or what it lets this phone do.
    pub tag: Option<String>,
    /// Whether the Landing stands on it.
    pub chosen: bool,
}

impl LandingRemotes {
    /// The Remotes `answered`, the Landing standing on `at`, or on none of
    /// them, and the one `asking` names by its key's fingerprint being asked
    /// whether it can.
    pub(crate) fn new(answered: &[Answered], at: Option<&Answered>, asking: Option<&str>) -> Self {
        Self {
            words: at.map_or_else(|| CHOOSE_REMOTE.to_owned(), |at| format!("On {}", at.name)),
            label: "Begin on".to_owned(),
            value: at.map_or_else(|| "No server chosen".to_owned(), |at| at.name.clone()),
            asking: answered
                .iter()
                .find(|remote| Some(remote.fingerprint.as_str()) == asking)
                .map(|remote| format!("Asking {}…", remote.name)),
            remotes: answered
                .iter()
                .map(|remote| LandingRemote {
                    remote: remote.fingerprint.clone(),
                    name: remote.name.clone(),
                    tag: if remote.unreached.is_some() {
                        Some("Unreachable".to_owned())
                    } else {
                        remote
                            .behind
                            .map(Behind::tag)
                            .or_else(|| remote.access(true).tag())
                    },
                    chosen: at.is_some_and(|at| at.fingerprint == remote.fingerprint),
                })
                .collect(),
        }
    }
}

/// What the listing knows of the Workspace the Landing stands in on its
/// Remote, which the Landing is drawn from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Known {
    /// The glyph of its Icon, where its Remote lists one this build knows.
    pub glyph: Option<String>,
    /// Its Description, where its Remote lists one.
    pub description: Option<String>,
    /// Whether its Remote reads Unreachable.
    pub unreachable: bool,
    /// The side too old for the other, where its Remote and the phone can no
    /// longer work together.
    pub behind: Option<Behind>,
    /// What its Remote lets this phone do.
    pub access: RemoteAccess,
    /// Whether the phone holds more than one Remote, and so names Origins.
    pub origin_named: bool,
    /// The Agent a Session begun there would get, as the Landing shows it.
    pub agent: Option<AgentShown>,
    /// What its Remote offers a Session begun there to run on, where it lets
    /// this phone begin one and its Model Catalog is in hand.
    pub offer: Option<Offer>,
    /// Why its Models can't be read, where nothing of it can.
    pub unread: Option<String>,
    /// What it may begin on there.
    pub worktrees: Worktrees,
}

impl Default for Known {
    /// Nothing known of a Remote, which is taken to limit nothing.
    fn default() -> Self {
        Self {
            glyph: None,
            description: None,
            unreachable: false,
            behind: None,
            access: RemoteAccess::unnamed(None),
            origin_named: false,
            agent: None,
            offer: None,
            unread: None,
            worktrees: Worktrees::default(),
        }
    }
}

/// The Agent a Session begun somewhere would get, as the Landing shows it:
/// in words, led by its Provider's glyph where it has one.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct AgentShown {
    pub words: String,
    pub glyph: Option<String>,
}

/// What a Session begun in a Workspace may begin on, as its Server says.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) enum Worktrees {
    /// Outside source control, or not yet known: its directory alone, and no
    /// choice.
    #[default]
    Directory,
    /// A Repository with a main Worktree, standing on the Checkout State
    /// `main` names where it is known, in which a new Worktree can be made.
    Repository { main: Option<String> },
    /// A bare Repository, which has no main Worktree to begin on.
    Bare,
}

/// What a Session begun in `listed` may begin on, by what its Remote lists
/// of it, and by `resolved`, how it last resolved it, where it has.
pub(crate) fn worktrees(
    listed: Option<&Workspace>,
    resolved: Option<&ResolvedWorkspace>,
) -> Worktrees {
    let workspace = resolved.map(|resolved| &resolved.workspace).or(listed);
    let Some(repository) = workspace.and_then(|workspace| workspace.repository.as_deref()) else {
        return Worktrees::Directory;
    };
    let bare = match resolved {
        Some(resolved) => {
            resolved.execution_status == ExecutionDirectoryStatus::RequiresWorkingCopy
        }
        None => matches!(repository.location, RepositoryLocation::Bare { .. }),
    };
    if bare {
        return Worktrees::Bare;
    }
    let available = matches!(
        repository.availability,
        SourceControlAvailability::Available
    ) && matches!(
        repository.capabilities.create_checkout,
        SourceControlCapability::Available
    ) && resolved.is_none_or(|resolved| {
        matches!(
            resolved.execution_status,
            ExecutionDirectoryStatus::Available
        )
    });
    if !available {
        return Worktrees::Directory;
    }
    let main = resolved.and_then(|resolved| {
        resolved
            .checkouts
            .iter()
            .find(|checkout| checkout.association.kind == CheckoutKind::Main)
            .and_then(checkout_state)
    });
    Worktrees::Repository { main }
}

/// The main Worktree's Checkout State as the Worktree Selector labels it,
/// where it was read.
fn checkout_state(checkout: &CheckoutSummary) -> Option<String> {
    if checkout.availability != SourceControlAvailability::Available {
        return None;
    }
    match checkout.revision.as_ref()? {
        CheckoutRevision::Branch { name, commit: None } => Some(format!("{name} (unborn)")),
        CheckoutRevision::Branch { name, .. } => Some(name.clone()),
        CheckoutRevision::Detached { commit } => Some(format!(
            "detached {}",
            commit.chars().take(8).collect::<String>()
        )),
        CheckoutRevision::Unknown => None,
    }
}

/// What the Worktree choice offers first: the main Worktree, by its Checkout
/// State where it is known.
fn on_main(main: Option<&str>) -> String {
    main.map_or_else(
        || "On the main worktree".to_owned(),
        |main| format!("On {main}"),
    )
}

/// What the Worktree choice offers second.
const NEW_WORKTREE: &str = "In a new worktree";

/// What the Landing offers to begin elsewhere by.
const ELSEWHERE: &str = "Begin somewhere else";

/// What the Landing reads where it stands at none of the Remotes held.
const CHOOSE_REMOTE: &str = "Choose a server";

/// What the Landing says while it finds a Workspace.
pub(crate) const FINDING: &str = "Finding a workspace…";

/// What the Landing says where its Workspace is a bare Repository.
pub(crate) const WORKING_COPY: &str = "This workspace is a bare repository. A session needs a \
     working copy of it to begin in, which this phone cannot choose yet.";

/// The Landing standing as `at` says, or at no Remote, offering `remotes` to
/// begin on, as the listing knows its Workspace, saying `note` beneath its
/// composer, its model selector as `choosing` stands.
pub(crate) fn landing(
    at: Option<&Stands>,
    remotes: Option<LandingRemotes>,
    known: &Known,
    note: Option<String>,
    choosing: Choosing<'_>,
) -> Landing {
    let Some(Stands {
        fingerprint,
        remote,
        workspace,
        finding,
    }) = at
    else {
        // The phone holds none, or the reader has yet to choose among them.
        let asks = if remotes.is_some() {
            "Choose a server or a workspace to begin in."
        } else {
            "Pair with a server to begin a session there"
        };
        return Landing {
            title: TITLE.to_owned(),
            place: String::new(),
            workspace: None,
            finding: None,
            asks: Some(asks.to_owned()),
            elsewhere: remotes.is_some().then(|| ELSEWHERE.to_owned()),
            remotes,
            worktree: None,
            working_copy: None,
            models: None,
            agent: None,
            waits: None,
            provider_glyph: None,
            unreachable: None,
            note,
            tag: None,
            withheld: None,
            placeholder: PLACEHOLDER.to_owned(),
            can_send: false,
            draft: LANDING_DRAFT.to_owned(),
        };
    };
    let workspace = workspace.as_ref();
    // With one Remote, naming it says nothing; and it is named once.
    let named_in_place = (known.origin_named && remotes.is_none()).then_some(remote.as_str());
    let place = named_in_place
        .into_iter()
        .chain(workspace.map(|workspace| workspace.name.as_str()))
        .collect::<Vec<_>>()
        .join(" · ");
    let named = if known.origin_named {
        remote.to_owned()
    } else {
        "The server".to_owned()
    };
    let unreachable = if known.unreachable {
        Some(format!(
            "{named} is unreachable. Nothing begins there until it answers."
        ))
    } else {
        known.behind.map(|behind| behind.landing_line(&named))
    };
    // Where no Session may begin, what keeps the Remote apart is said in the
    // composer's place too, being the nearer reason.
    let (withheld, unreachable) = match known.access.why_not_operated() {
        Some(withheld) => (Some(unreachable.unwrap_or(withheld)), None),
        None => (None, unreachable),
    };
    let (worktree, working_copy) = match (workspace, &known.worktrees) {
        (None, _) | (_, Worktrees::Directory) => (None, None),
        (Some(_), Worktrees::Repository { main }) => (
            Some(WorktreeChoice {
                main: on_main(main.as_deref()),
                new: NEW_WORKTREE.to_owned(),
            }),
            None,
        ),
        (Some(_), Worktrees::Bare) => (None, Some(WORKING_COPY.to_owned())),
    };
    let begins_there = workspace.is_some()
        && unreachable.is_none()
        && withheld.is_none()
        && working_copy.is_none();
    let models = known
        .offer
        .as_ref()
        .and_then(|offer| offer.selector(choosing));
    // What keeps the Remote apart, or the Workspace from being begun in, is
    // the nearer reason.
    let waits = begins_there
        .then(|| waits(choosing.chosen, known))
        .flatten();
    // The selector says the Agent where it stands; and what a Server would
    // give is not known while it is out of reach.
    let shown = known.agent.as_ref().filter(|_| {
        models.is_none() && waits.is_none() && !known.unreachable && known.behind.is_none()
    });
    Landing {
        title: TITLE.to_owned(),
        place,
        workspace: workspace.map(|workspace| LandingWorkspace {
            id: format!("{fingerprint}/{}", workspace.id.0),
            glyph: known.glyph.clone(),
            name: workspace.name.clone(),
            description: known.description.clone(),
        }),
        asks: (workspace.is_none() && !finding).then(|| asks(named_in_place)),
        finding: (*finding && unreachable.is_none() && withheld.is_none())
            .then(|| FINDING.to_owned()),
        remotes,
        elsewhere: Some(ELSEWHERE.to_owned()),
        models,
        agent: shown.map(|agent| agent.words.clone()),
        provider_glyph: shown.and_then(|agent| agent.glyph.clone()),
        can_send: begins_there && waits.is_none(),
        waits,
        worktree,
        working_copy,
        unreachable,
        note,
        tag: known.access.tag(),
        withheld,
        placeholder: PLACEHOLDER.to_owned(),
        draft: LANDING_DRAFT.to_owned(),
    }
}

/// Why nothing begins with `chosen` yet on the Remote `known` is of, where it
/// is not known whether that offers it.
pub(crate) fn waits(chosen: Option<&AgentSelection>, known: &Known) -> Option<LandingWaits> {
    let offer = known.offer.as_ref();
    Some(
        match models::waits(chosen, offer, known.unread.as_deref())? {
            Waits::Loading => LandingWaits {
                words: "The models are still loading. A session can begin once they have."
                    .to_owned(),
                failed: false,
                own: None,
            },
            Waits::Unread(why) => LandingWaits {
                words: format!(
                    "Could not load the models here: {}.{}",
                    why.trim_end_matches('.'),
                    if offer.is_some_and(Offer::has_a_model) {
                        " Choose another to begin a session."
                    } else {
                        ""
                    }
                ),
                failed: true,
                own: (!offer.is_some_and(Offer::stands_the_servers_own))
                    .then(|| "Use the server's own model".to_owned()),
            },
        },
    )
}

/// What the Landing says where it stands in no Workspace of its Remote, naming
/// the Remote `named` where nothing else on it does.
pub(crate) fn asks(named: Option<&str>) -> String {
    let on = named
        .map(|remote| format!(" on {remote}"))
        .unwrap_or_default();
    format!("Choose a workspace{on} to begin in.")
}

/// Said where a Server says a Session begun now would get no Agent: no
/// Provider can serve, or its Models are not known yet. Its refusal says
/// the rest.
pub(crate) const AGENT_UNAVAILABLE: &str = "Agent unavailable";

/// The Agent `agent` says a new Session would get, in words, named as the
/// catalog `providers` holds names its Provider, its Model and each choice
/// made of its Options, and led by its Provider's glyph; without its mode,
/// where the Server takes none of this phone, as `access` says.
pub(crate) fn agent_words(
    agent: &NewSessionAgent,
    providers: &Providers,
    access: &RemoteAccess,
) -> AgentShown {
    match agent {
        NewSessionAgent::NoAgent => AgentShown {
            words: AGENT_UNAVAILABLE.to_owned(),
            glyph: None,
        },
        NewSessionAgent::Agent(selection) => {
            selection_words(&as_allowed(selection, providers, access), providers)
        }
    }
}

/// `selection` as "Claude · Fable 5.2 · high", by its parts; led by its
/// Provider's glyph.
fn selection_words(selection: &AgentSelection, providers: &Providers) -> AgentShown {
    let SelectionParts {
        provider: Named { name, glyph },
        model,
        choices,
    } = selection_parts(selection, providers);
    let words = [name, model]
        .into_iter()
        .chain(choices)
        .collect::<Vec<_>>()
        .join(" · ");
    AgentShown { words, glyph }
}

/// What an Agent Selection is worded from: its Provider, its Model's name,
/// and each choice made of its Options.
pub(crate) struct SelectionParts {
    pub provider: Named,
    pub model: String,
    pub choices: Vec<String>,
}

/// The parts of `selection`, by the names the catalog `providers` holds
/// gives, each choice of an Option by its label and each Option turned on by
/// its own, and by its identities where it gives none, a Native Provider by
/// its own name.
pub(crate) fn selection_parts(selection: &AgentSelection, providers: &Providers) -> SelectionParts {
    let model = providers
        .catalog()
        .and_then(|models| models.model(&selection.provider, &selection.model));
    let choices = selection
        .options
        .iter()
        .filter_map(|chosen| {
            let option = model?
                .options
                .iter()
                .find(|option| option.id == chosen.id)?;
            match (&option.kind, &chosen.value) {
                (ModelOptionKind::Select { choices, .. }, ModelOptionValue::Select { choice }) => {
                    choices
                        .iter()
                        .find(|candidate| candidate.id == *choice)
                        .map(|candidate| candidate.label.clone())
                }
                (ModelOptionKind::Toggle { .. }, ModelOptionValue::Toggle { enabled: true }) => {
                    Some(option.label.clone())
                }
                _ => None,
            }
        })
        .collect();
    SelectionParts {
        provider: providers.named(&selection.provider),
        model: model.map_or_else(
            || selection.model.as_str().to_owned(),
            |model| model.display_name.clone(),
        ),
        choices,
    }
}

/// How a Session being begun stands, until its Server is seen holding it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Progress {
    /// Its Server has yet to answer.
    Starting,
    /// Its Server refused it, as it says, and holds no Session of it.
    Refused(String),
    /// Its Server does not let this phone begin it, as it says, so asking
    /// again is not offered.
    Forbidden(String),
    /// Its Server never answered, so it may have begun: the screen watches
    /// for the Session, and never says it was refused.
    MayHaveBegun,
}

/// A Session being begun from the Landing, until its Server answers with
/// the Session it made: what an open Session's screen holds of its own in
/// the meantime.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Provisional {
    /// The identity the core chose for it.
    pub session_id: SessionId,
    /// Where it begins: the Workspace's main Worktree.
    pub directory: PathBuf,
    /// Its first Prompt.
    pub prompt: InitialPrompt,
    /// Where it stands, beneath its Title, as its frame names it.
    pub place: String,
    pub progress: Progress,
    /// The new Worktree it begins in, where one was chosen.
    pub worktree: Option<NewWorktree>,
    /// The Agent chosen for it on the Landing, where one was: none leaves
    /// it to its Server, which gives it its own.
    pub agent: Option<AgentSelection>,
    /// What keeps the Agent it runs on among the ones Sessions were begun
    /// with, once its Server is seen holding it, and not before: taken as it
    /// is, so it is kept once.
    pub keeping: Option<Keeping>,
    /// The Session its Server holds, once it is seen, which replaces it.
    pub created: Option<Box<SessionSnapshot>>,
    /// Its Prompt as the Landing's draft keeps it on its way, where it was
    /// sent from the Landing: until its Server answers with the Session.
    pub sent: Option<crate::drafts::Sent>,
    /// Whether any asking to begin it may have reached its Server, so that it
    /// may have begun however a later asking is refused: once so, for good.
    pub may_have_reached: bool,
}

/// What keeps the Agent a Session being begun runs on, once it is begun.
#[derive(Clone)]
pub(crate) struct Keeping {
    /// The Agent it runs on: the one chosen, or its Server's own.
    used: AgentSelection,
    keep: std::sync::Arc<dyn Fn(AgentSelection) + Send + Sync>,
}

impl PartialEq for Keeping {
    fn eq(&self, other: &Self) -> bool {
        self.used == other.used && std::sync::Arc::ptr_eq(&self.keep, &other.keep)
    }
}

impl Eq for Keeping {}

impl std::fmt::Debug for Keeping {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Keeping")
            .field("used", &self.used)
            .finish_non_exhaustive()
    }
}

/// A new Worktree a Session being begun is to begin in, which its Server
/// prepares first.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct NewWorktree {
    /// The identity of its preparation, the same however often it is asked,
    /// so a preparation the Server made already resumes.
    pub preparation: PreparationId,
    /// Where the Server made it, once it answered that it stands ready.
    pub prepared: Option<PathBuf>,
}

impl Provisional {
    /// The Session `session_id` begun at `directory` with the Prompt `text`,
    /// standing at `place`, on the Workspace's main Worktree.
    pub fn new(session_id: SessionId, directory: PathBuf, text: String, place: String) -> Self {
        Self {
            session_id,
            directory,
            prompt: prompt(text),
            place,
            progress: Progress::Starting,
            worktree: None,
            agent: None,
            keeping: None,
            created: None,
            sent: None,
            may_have_reached: false,
        }
    }

    /// The same, its Prompt kept on its way in the Landing's draft as
    /// `sent`.
    pub fn sent_from_landing(self, sent: crate::drafts::Sent) -> Self {
        Self {
            sent: Some(sent),
            ..self
        }
    }

    /// The same, to run on the Agent `agent`, chosen on the Landing, or on
    /// its Server's own, given none.
    pub fn on(self, agent: Option<AgentSelection>) -> Self {
        Self { agent, ..self }
    }

    /// The same, the Agent `used`, which it runs on, kept by `keep` once
    /// its Server is seen holding it.
    pub fn keeping(
        self,
        used: AgentSelection,
        keep: impl Fn(AgentSelection) + Send + Sync + 'static,
    ) -> Self {
        Self {
            keeping: Some(Keeping {
                used,
                keep: std::sync::Arc::new(keep),
            }),
            ..self
        }
    }

    /// Holds the Agent chosen for it, and the one it runs on, to what its
    /// Server takes of this phone by now, as `offer` says: either was chosen
    /// before it is asked for, and what the Server lets this phone do may
    /// have changed meanwhile.
    pub fn hold_to(&mut self, offer: &Offer) {
        let used = self.keeping.as_mut().map(|keeping| &mut keeping.used);
        offer.hold(&mut self.agent, used);
    }

    /// Takes `created` as the Session its Server holds, which replaces it:
    /// answered with as it was asked for, or found held after an asking
    /// whose answer never came. Begun, the Agent it runs on is kept.
    pub fn made(&mut self, created: SessionSnapshot) {
        self.created = Some(Box::new(created));
        if let Some(Keeping { used, keep }) = self.keeping.take() {
            keep(used);
        }
    }

    /// The Provider of the Agent chosen for it, which its new Worktree is
    /// prepared for; none where its Server is left to say.
    pub fn chosen_provider(&self) -> Option<ProviderId> {
        self.agent.as_ref().map(|agent| agent.provider.clone())
    }

    /// The same, in a new Worktree of the Repository at `directory`.
    pub fn in_new_worktree(mut self) -> Self {
        self.worktree = Some(NewWorktree {
            preparation: PreparationId::default(),
            prepared: None,
        });
        self
    }

    /// The request that prepares its new Worktree, for the Provider
    /// `provider` the Session will run on, where one is to be prepared yet.
    /// Its preparation id makes it the same preparation however often it is
    /// asked.
    pub fn preparation(&self, provider: ProviderId) -> Option<PrepareCheckoutRequest> {
        let worktree = self.worktree.as_ref()?;
        if worktree.prepared.is_some() {
            return None;
        }
        Some(PrepareCheckoutRequest {
            id: worktree.preparation,
            source: ExecutionDirectory {
                path: self.directory.clone(),
            },
            prompt: PreparationPrompt {
                linked_pull_requests: Vec::new(),
                linked_issues: Vec::new(),
                text: self.prompt.text.clone(),
                skill_invocations: Vec::new(),
                attachments: Vec::new(),
            },
            provider,
            intended_session: Some(self.session_id),
        })
    }

    /// Whether a new Worktree is still to be prepared for it.
    pub fn preparing(&self) -> bool {
        self.worktree
            .as_ref()
            .is_some_and(|worktree| worktree.prepared.is_none())
    }

    /// Takes the new Worktree as prepared at `destination`.
    pub fn prepared(&mut self, destination: PathBuf) {
        if let Some(worktree) = self.worktree.as_mut() {
            worktree.prepared = Some(destination);
        }
    }

    /// The request that begins it, in the new Worktree once it is prepared.
    /// Its Session id and its Prompt id make it the same creation however
    /// often it is asked.
    pub fn request(&self) -> CreateSessionRequest {
        let prepared = self.worktree.as_ref().and_then(|worktree| {
            worktree
                .prepared
                .as_ref()
                .map(|destination| (worktree.preparation, destination))
        });
        CreateSessionRequest {
            linked_issues: Vec::new(),
            linked_pull_requests: Vec::new(),
            preparation_id: prepared.map(|(preparation, _)| preparation),
            // The Agent chosen on the Landing, or the Server's own.
            agent_selection: self.agent.clone(),
            execution_directory: ExecutionDirectory {
                path: prepared.map_or_else(|| self.directory.clone(), |(_, at)| at.clone()),
            },
            prompt: self.prompt.clone(),
            session_id: Some(self.session_id),
            approval_posture: None,
        }
    }

    /// What its bar reads while its Server has yet to answer: "Creating
    /// worktree" while a new one is prepared, and "Starting" after.
    pub fn bar_words(&self) -> &'static str {
        if self.preparing() {
            CREATING_WORKTREE
        } else {
            crate::frame::STARTING
        }
    }

    /// Its Title: the first line of its Prompt.
    pub fn title(&self) -> String {
        self.prompt
            .text
            .lines()
            .map(str::trim)
            .find(|line| !line.is_empty())
            .unwrap_or_default()
            .to_owned()
    }

    /// Whether its Server has yet to answer.
    pub fn starting(&self) -> bool {
        self.progress == Progress::Starting
    }

    /// Whether, standing unanswered or refused, it may have begun all the
    /// same: its last asking went unanswered, or an earlier one may have
    /// reached its Server.
    pub fn may_have_begun(&self) -> bool {
        self.progress == Progress::MayHaveBegun || self.may_have_reached
    }

    /// Asks again, as "Try again" does: the same creation.
    pub fn ask_again(&mut self) {
        self.progress = Progress::Starting;
    }

    /// Replaces its Prompt with `text`, under a Prompt id of its own, and
    /// asks again: a creation of its own, unless the Server holds the
    /// Session already.
    pub fn replace(&mut self, text: String) {
        self.prompt = prompt(text);
        self.progress = Progress::Starting;
    }
}

/// `text` as a first Prompt, under an identity of its own.
fn prompt(text: String) -> InitialPrompt {
    InitialPrompt {
        id: shaman_protocol::PromptId::new(),
        text,
        references: Vec::new(),
        skill_invocations: Vec::new(),
        attachments: Vec::new(),
    }
}

/// The Provider a new Worktree is prepared for where no Agent was chosen, as
/// `health` says it: that of the Agent a Session begun with none would get;
/// none where the Server names no Agent.
pub(crate) fn worktree_provider(health: &Health) -> Option<ProviderId> {
    match health.new_session_agent() {
        NewSessionAgent::Agent(selection) => Some(selection.provider),
        NewSessionAgent::NoAgent => None,
    }
}

/// What the bar of a Session being begun reads while its new Worktree is
/// prepared.
pub(crate) const CREATING_WORKTREE: &str = "Creating worktree";

/// Why a beginning in a new Worktree is refused where its Server names no
/// Agent a Session would get, whose Provider the Worktree is prepared for.
pub(crate) const NO_AGENT_FOR_WORKTREE: &str =
    "the server names no agent to prepare a new worktree for";

/// Why a beginning in a new Worktree stands refused where the preparation's
/// answer never came: nothing was begun, and trying again resumes it.
pub(crate) const PREPARATION_UNANSWERED: &str =
    "the server did not answer while the worktree was being prepared";

/// What the row a refusal stands as says: why, after the words the TUI
/// leads its row with.
pub(crate) fn refused_words(why: &str) -> String {
    format!("Could not create session: {why}")
}

/// What the row a beginning whose answer never came stands as says.
pub(crate) const MAYBE_BEGUN: &str = "The server did not answer, so the session may have begun";

/// What the Landing says once a beginning whose answer never came is left,
/// its Prompt back in the field.
pub(crate) const MAYBE_BEGUN_LEFT: &str = "The server did not answer, so a session may have begun \
     with this prompt. Look for it in the listing before sending it again.";

/// What the composer says where a Prompt written instead of a refused one
/// found the Session begun with the first after all.
pub(crate) const BEGUN_WITH_THE_FIRST: &str =
    "The session had begun with its first prompt, so this one was not sent";

#[cfg(test)]
mod tests {
    use super::*;
    use shaman_protocol::{ModelCatalog, WorkspaceId};

    use crate::{landing::LandingPlace, providers::UNCATALOGUED};

    /// The Landing with nothing chosen on it.
    fn landing(
        at: Option<(&str, Option<&LandingPlace>)>,
        known: &Known,
        note: Option<String>,
    ) -> Landing {
        let at = at.map(|(remote, workspace)| stands(remote, workspace));
        super::landing(at.as_ref(), None, known, note, Choosing::default())
    }

    fn stands(remote: &str, workspace: Option<&LandingPlace>) -> Stands {
        Stands {
            fingerprint: format!("{remote}-key"),
            remote: remote.to_owned(),
            workspace: workspace.cloned(),
            finding: false,
        }
    }

    /// What a Server that limits nothing lets this phone do.
    fn unlimited() -> RemoteAccess {
        RemoteAccess::unnamed(None)
    }

    fn remembered(name: &str) -> LandingPlace {
        LandingPlace {
            id: WorkspaceId(name.to_owned()),
            path: PathBuf::from(name),
            name: name.to_owned(),
            cloned_from: None,
        }
    }

    #[test]
    fn the_landing_names_where_it_begins_and_offers_send_there() {
        let workspace = remembered("shaman");
        let known = Known {
            glyph: Some("\u{e7a8}".to_owned()),
            description: Some("A terminal client for coding agents".to_owned()),
            unreachable: false,
            behind: None,
            access: RemoteAccess::new("desk", None),
            origin_named: true,
            agent: None,
            offer: None,
            unread: None,
            worktrees: Worktrees::Directory,
        };
        let landing = landing(Some(("desk", Some(&workspace))), &known, None);
        assert_eq!(landing.title, "New session");
        assert_eq!(landing.place, "desk · shaman");
        assert_eq!(
            landing.workspace,
            Some(LandingWorkspace {
                id: "desk-key/shaman".to_owned(),
                glyph: Some("\u{e7a8}".to_owned()),
                name: "shaman".to_owned(),
                description: Some("A terminal client for coding agents".to_owned()),
            })
        );
        assert_eq!(landing.asks, None);
        assert_eq!(landing.unreachable, None);
        assert_eq!(landing.note, None);
        assert!(landing.can_send);
        assert_eq!(landing.draft, LANDING_DRAFT);
    }

    fn catalog() -> ModelCatalog {
        serde_json::from_value(serde_json::json!({
            "providers": [{
                "provider": "claude",
                "display_name": "Claude",
                "status": {"state": "fresh"},
                "models": [{
                    "provider": "claude",
                    "id": "claude-fable-5-2",
                    "display_name": "Fable 5.2",
                    "description": "",
                    "is_default": true,
                    "availability": "available",
                    "details": serde_json::to_value(shaman_protocol::ModelDetails::default()).unwrap(),
                    "options": [{
                        "id": "effort",
                        "label": "Effort",
                        "description": null,
                        "role": "reasoning_effort",
                        "kind": {
                            "type": "select",
                            "default": "medium",
                            "choices": [
                                {"id": "medium", "label": "medium", "description": null,
                                 "availability": "available"},
                                {"id": "high", "label": "high", "description": null,
                                 "availability": "available"}
                            ]
                        }
                    }]
                }]
            }]
        }))
        .expect("a Model Catalog")
    }

    fn fable(effort: &str) -> AgentSelection {
        serde_json::from_value(serde_json::json!({
            "provider": "claude",
            "model": "claude-fable-5-2",
            "options": [{"id": "effort", "value": {"type": "select", "choice": effort}}]
        }))
        .expect("an Agent Selection")
    }

    /// An ACP Provider's catalog, as a Server since ACP Providers lists one:
    /// its Mode a choice, and a toggle the user may turn on.
    fn acp_catalog() -> ModelCatalog {
        serde_json::from_value(serde_json::json!({
            "providers": [{
                "provider": "gemini",
                "display_name": "Gemini CLI",
                "status": {"state": "fresh"},
                "kind": "acp",
                "capabilities": {"supports_steer": false},
                "models": [{
                    "provider": "gemini",
                    "id": "gemini-3-pro",
                    "display_name": "Gemini 3 Pro",
                    "description": "",
                    "is_default": true,
                    "availability": "available",
                    "details": serde_json::to_value(shaman_protocol::ModelDetails::default()).unwrap(),
                    "options": [
                        {
                            "id": "mode",
                            "label": "Mode",
                            "description": null,
                            "role": "mode",
                            "kind": {
                                "type": "select",
                                "default": "default",
                                "choices": [
                                    {"id": "default", "label": "Default", "description": null,
                                     "availability": "available"},
                                    {"id": "yolo", "label": "YOLO", "description": null,
                                     "availability": "available"}
                                ]
                            }
                        },
                        {
                            "id": "sandbox",
                            "label": "Sandbox",
                            "description": null,
                            "role": "other",
                            "kind": {"type": "toggle", "default": false}
                        },
                        {
                            "id": "checkpoints",
                            "label": "Checkpoints",
                            "description": null,
                            "role": "other",
                            "kind": {"type": "toggle", "default": true}
                        }
                    ]
                }]
            }]
        }))
        .expect("an ACP Provider's Model Catalog")
    }

    #[test]
    fn an_option_turned_on_is_named_by_its_label_and_one_turned_off_is_not() {
        let selection: AgentSelection = serde_json::from_value(serde_json::json!({
            "provider": "gemini",
            "model": "gemini-3-pro",
            "options": [
                {"id": "mode", "value": {"type": "select", "choice": "yolo"}},
                {"id": "sandbox", "value": {"type": "toggle", "enabled": true}},
                {"id": "checkpoints", "value": {"type": "toggle", "enabled": false}}
            ]
        }))
        .expect("an Agent Selection");
        assert_eq!(
            agent_words(
                &NewSessionAgent::Agent(selection.clone()),
                &Providers::of(acp_catalog()),
                &unlimited()
            ),
            AgentShown {
                words: "Gemini CLI · Gemini 3 Pro · YOLO · Sandbox".to_owned(),
                glyph: Some(shaman_icons::ACP_PROVIDER.to_string()),
            }
        );
        assert_eq!(
            agent_words(
                &NewSessionAgent::Agent(selection.clone()),
                &Providers::of(acp_catalog()),
                &RemoteAccess::unnamed(Some(shaman_protocol::PeerGrantPreset::Observe.grant()))
            )
            .words,
            "Gemini CLI · Gemini 3 Pro · Sandbox",
            "without its mode, where none is taken of this phone"
        );
        assert_eq!(
            agent_words(
                &NewSessionAgent::Agent(selection),
                &UNCATALOGUED,
                &unlimited()
            ),
            AgentShown {
                words: "gemini · gemini-3-pro".to_owned(),
                glyph: None,
            },
            "an ACP Provider by its identifier before the catalog names it, text alone"
        );
    }

    #[test]
    fn the_agent_is_named_as_the_model_catalog_names_it_and_unavailable_where_there_is_none() {
        let models = Providers::of(catalog());
        let words = |agent: &NewSessionAgent, providers: &Providers| {
            agent_words(agent, providers, &unlimited()).words
        };
        assert_eq!(
            words(&NewSessionAgent::Agent(fable("high")), &models),
            "Claude · Fable 5.2 · high"
        );
        assert_eq!(
            agent_words(
                &NewSessionAgent::Agent(fable("high")),
                &models,
                &unlimited()
            )
            .glyph,
            shaman_icons::provider_glyph("claude").map(String::from),
            "led by its Provider's glyph"
        );
        assert_eq!(
            words(&NewSessionAgent::Agent(fable("high")), &UNCATALOGUED),
            "Claude · claude-fable-5-2",
            "by its identities before the catalog names it, a Native Provider by its own name"
        );
        assert_eq!(
            agent_words(&NewSessionAgent::NoAgent, &models, &unlimited()),
            AgentShown {
                words: "Agent unavailable".to_owned(),
                glyph: None,
            }
        );
        let landing = landing(
            Some(("desk", Some(&remembered("shaman")))),
            &Known {
                agent: Some(AgentShown {
                    words: "Gemini CLI · Gemini 3 Pro".to_owned(),
                    glyph: Some(shaman_icons::ACP_PROVIDER.to_string()),
                }),
                ..Known::default()
            },
            None,
        );
        assert_eq!(landing.agent.as_deref(), Some("Gemini CLI · Gemini 3 Pro"));
        assert_eq!(
            landing.provider_glyph,
            Some(shaman_icons::ACP_PROVIDER.to_string())
        );
    }

    #[test]
    fn with_one_remote_the_landing_names_no_origin_beneath_its_title() {
        let workspace = remembered("shaman");
        let one = Known::default();
        assert_eq!(
            landing(Some(("desk", Some(&workspace))), &one, None).place,
            "shaman"
        );
        let nowhere = landing(Some(("desk", None)), &one, None);
        assert_eq!(nowhere.place, "");
        assert_eq!(nowhere.asks, Some(asks(None)));
        assert!(!nowhere.asks.unwrap().contains("desk"));
    }

    #[test]
    fn a_landing_names_its_remote_once_and_begins_nothing_until_it_stands_in_a_workspace() {
        let workspace = remembered("shaman");
        let remotes = || {
            Some(LandingRemotes {
                words: "On desk".to_owned(),
                label: String::new(),
                value: String::new(),
                asking: None,
                remotes: Vec::new(),
            })
        };
        let several = Known {
            origin_named: true,
            ..Known::default()
        };
        let shown = |at: Option<&Stands>, known: &Known| {
            super::landing(at, remotes(), known, None, Choosing::default())
        };

        let landing = shown(Some(&stands("desk", Some(&workspace))), &several);
        assert_eq!(landing.place, "shaman", "the control beneath names desk");
        let landing = shown(Some(&stands("desk", None)), &several);
        assert_eq!(landing.asks, Some(asks(None)));
        assert!(!landing.can_send);

        let looking = Stands {
            finding: true,
            ..stands("desk", None)
        };
        let landing = shown(Some(&looking), &several);
        assert_eq!(
            (landing.finding.as_deref(), landing.asks, landing.can_send),
            (Some(FINDING), None, false)
        );
        let landing = shown(
            Some(&looking),
            &Known {
                unreachable: true,
                ..several
            },
        );
        assert_eq!(landing.finding, None, "what keeps it from looking is said");
        assert!(landing.unreachable.is_some());

        let nowhere = shown(None, &Known::default());
        assert_eq!(
            nowhere.asks.as_deref(),
            Some("Choose a server or a workspace to begin in.")
        );
        assert!(nowhere.elsewhere.is_some() && !nowhere.can_send);
    }

    #[test]
    fn on_an_unreachable_remote_nothing_begins_and_send_is_not_offered() {
        let workspace = remembered("shaman");
        let unreachable = |origin_named| {
            landing(
                Some(("desk", Some(&workspace))),
                &Known {
                    unreachable: true,
                    origin_named,
                    ..Known::default()
                },
                None,
            )
        };
        let landing = unreachable(true);
        assert_eq!(
            landing.unreachable.as_deref(),
            Some("desk is unreachable. Nothing begins there until it answers.")
        );
        assert!(!landing.can_send);
        assert!(landing.workspace.is_some(), "it still says where");
        assert_eq!(
            unreachable(false).unreachable.as_deref(),
            Some("The server is unreachable. Nothing begins there until it answers.")
        );
    }

    #[test]
    fn where_no_session_may_be_begun_the_landing_says_why_in_its_composers_place() {
        use shaman_protocol::{PeerGrant, PeerGrantPreset, PostureCeiling};

        let workspace = remembered("shaman");
        let at = |grant, unreachable| {
            landing(
                Some(("desk", Some(&workspace))),
                &Known {
                    access: RemoteAccess::new("desk", Some(grant)),
                    unreachable,
                    origin_named: true,
                    ..Known::default()
                },
                None,
            )
        };
        let reading = at(PeerGrantPreset::Observe.grant(), false);
        assert_eq!(
            reading.withheld.as_deref(),
            Some("Read-only access on desk — ask its owner to allow operating sessions")
        );
        assert_eq!(reading.tag.as_deref(), Some("read-only"));
        assert!(!reading.can_send);
        assert!(reading.workspace.is_some(), "it still says where");
        assert!(reading.elsewhere.is_some(), "and offers another server's");

        let paused = at(PeerGrant::new([], PostureCeiling::Ask), false);
        assert_eq!(
            paused.withheld.as_deref(),
            Some("Access to desk is paused. Its owner can resume it there.")
        );

        let apart = at(PeerGrantPreset::Observe.grant(), true);
        assert_eq!(
            apart.withheld.as_deref(),
            Some("desk is unreachable. Nothing begins there until it answers.")
        );
        assert_eq!(apart.unreachable, None, "said once");

        let limited = at(PeerGrantPreset::Operate.grant(), false);
        assert_eq!(limited.withheld, None);
        assert_eq!(limited.tag.as_deref(), Some("routine limit"));
        assert!(limited.can_send, "what it begins is held to the limit");
    }

    #[test]
    fn where_no_workspace_is_remembered_the_landing_asks_for_one_and_offers_no_send() {
        let landing = landing(
            Some(("desk", None)),
            &Known {
                origin_named: true,
                ..Known::default()
            },
            None,
        );
        assert_eq!(landing.place, "desk");
        assert_eq!(landing.workspace, None);
        assert_eq!(landing.asks, Some(asks(Some("desk"))));
        assert!(!landing.can_send);
    }

    #[test]
    fn a_provisional_session_is_titled_by_the_first_line_of_its_prompt() {
        let provisional = Provisional::new(
            SessionId::new(),
            PathBuf::from("shaman"),
            "\n  Draw the invite as a QR code  \nin half-blocks".to_owned(),
            "shaman".to_owned(),
        );
        assert_eq!(provisional.title(), "Draw the invite as a QR code");
        let request = provisional.request();
        assert_eq!(request.session_id, Some(provisional.session_id));
        assert_eq!(request.prompt.id, provisional.prompt.id);
        assert_eq!(
            request.agent_selection, None,
            "nothing chosen, its Agent is left to its Server"
        );
        assert_eq!(request.preparation_id, None, "on the main Worktree");
        assert_eq!(request.execution_directory.path, PathBuf::from("shaman"));
    }

    #[test]
    fn asked_again_it_is_the_same_creation_and_written_instead_a_prompt_of_its_own() {
        let mut provisional = Provisional::new(
            SessionId::new(),
            PathBuf::from("shaman"),
            "Draw the invite".to_owned(),
            "shaman".to_owned(),
        );
        let first = provisional.request();
        provisional.progress = Progress::MayHaveBegun;
        provisional.ask_again();
        assert!(provisional.starting());
        assert_eq!(provisional.request(), first, "the same creation");

        provisional.progress = Progress::Refused("no".to_owned());
        provisional.replace("Trim the quiet zone".to_owned());
        assert_eq!(provisional.prompt.text, "Trim the quiet zone");
        assert_ne!(provisional.prompt.id, first.prompt.id);
        assert_eq!(provisional.session_id, first.session_id.unwrap());
        assert!(provisional.starting());
    }

    fn repository(location: RepositoryLocation) -> Workspace {
        serde_json::from_value(serde_json::json!({
            "id": "git:shaman",
            "path": "shaman",
            "repository": {
                "id": "git:shaman",
                "system": "git",
                "metadata_directory": ".git",
                "location": location,
                "availability": {"status": "available"},
                "capabilities": {
                    "list_checkouts": {"status": "available"},
                    "create_checkout": {"status": "available"},
                    "recover_checkout": {"status": "available"},
                    "remove_checkout": {"status": "available"},
                },
            },
            "source_control": {"status": "available"},
            "icon": null,
            "description": null,
        }))
        .expect("a Workspace")
    }

    fn resolved(
        workspace: Workspace,
        status: &str,
        revision: serde_json::Value,
    ) -> ResolvedWorkspace {
        serde_json::from_value(serde_json::json!({
            "execution_status": {"status": status},
            "workspace": workspace,
            "execution_directory": {"path": "shaman"},
            "checkout": null,
            "checkouts": [{
                "association": {
                    "recovery_revision": null,
                    "reclaim": null,
                    "id": "main",
                    "repository": "git:shaman",
                    "root": "shaman",
                    "kind": "main",
                },
                "revision": revision,
                "availability": {"status": "available"},
            }],
        }))
        .expect("a resolved Workspace")
    }

    fn main_root() -> RepositoryLocation {
        RepositoryLocation::Main {
            root: PathBuf::from("shaman"),
        }
    }

    #[test]
    fn a_repository_offers_its_main_worktree_by_its_checkout_state_or_a_new_one() {
        let listed = repository(main_root());
        assert_eq!(
            worktrees(Some(&listed), None),
            Worktrees::Repository { main: None },
            "offered as listed, before it resolves"
        );
        let branch =
            serde_json::json!({"kind": "branch", "name": "develop", "commit": "1a2b3c4d5e"});
        assert_eq!(
            worktrees(
                Some(&listed),
                Some(&resolved(listed.clone(), "available", branch))
            ),
            Worktrees::Repository {
                main: Some("develop".to_owned())
            }
        );
        let detached = serde_json::json!({"kind": "detached", "commit": "1a2b3c4d5e6f"});
        assert_eq!(
            worktrees(None, Some(&resolved(listed.clone(), "available", detached))),
            Worktrees::Repository {
                main: Some("detached 1a2b3c4d".to_owned())
            }
        );
        let unborn = serde_json::json!({"kind": "branch", "name": "main", "commit": null});
        assert_eq!(
            worktrees(None, Some(&resolved(listed, "available", unborn))),
            Worktrees::Repository {
                main: Some("main (unborn)".to_owned())
            }
        );

        let workspace = remembered("shaman");
        let at = |worktrees| {
            landing(
                Some(("desk", Some(&workspace))),
                &Known {
                    worktrees,
                    ..Known::default()
                },
                None,
            )
        };
        let offered = at(Worktrees::Repository {
            main: Some("develop".to_owned()),
        });
        assert_eq!(
            offered.worktree,
            Some(WorktreeChoice {
                main: "On develop".to_owned(),
                new: "In a new worktree".to_owned(),
            })
        );
        assert!(offered.can_send);
        assert_eq!(
            at(Worktrees::Repository { main: None })
                .worktree
                .map(|choice| choice.main),
            Some("On the main worktree".to_owned())
        );
        let outside = at(Worktrees::Directory);
        assert_eq!(outside.worktree, None, "outside source control");
        assert!(outside.can_send);
    }

    #[test]
    fn a_bare_repository_offers_no_worktree_and_no_send() {
        let bare = repository(RepositoryLocation::Bare {
            root: PathBuf::from("mirror.git"),
        });
        assert_eq!(worktrees(Some(&bare), None), Worktrees::Bare);
        let branch = serde_json::json!({"kind": "branch", "name": "main", "commit": "1a2b"});
        assert_eq!(
            worktrees(
                Some(&bare),
                Some(&resolved(bare.clone(), "requires_working_copy", branch))
            ),
            Worktrees::Bare
        );
        let workspace = remembered("mirror.git");
        let landing = landing(
            Some(("desk", Some(&workspace))),
            &Known {
                worktrees: Worktrees::Bare,
                ..Known::default()
            },
            None,
        );
        assert_eq!(landing.worktree, None);
        assert_eq!(landing.working_copy.as_deref(), Some(WORKING_COPY));
        assert!(!landing.can_send, "a working copy must be chosen");
        assert_eq!(
            worktrees(Some(&Workspace::directory(PathBuf::from("notes"))), None),
            Worktrees::Directory
        );
    }

    #[test]
    fn a_session_begun_in_a_new_worktree_prepares_it_first_and_begins_there() {
        let mut provisional = Provisional::new(
            SessionId::new(),
            PathBuf::from("shaman"),
            "Tidy the build".to_owned(),
            "shaman".to_owned(),
        )
        .in_new_worktree();
        assert_eq!(provisional.bar_words(), "Creating worktree");
        let preparation = provisional
            .preparation(ProviderId::new("claude"))
            .expect("a preparation to ask");
        assert_eq!(preparation.source.path, PathBuf::from("shaman"));
        assert_eq!(preparation.prompt.text, "Tidy the build");
        assert_eq!(preparation.intended_session, Some(provisional.session_id));
        assert_eq!(
            provisional
                .preparation(ProviderId::new("claude"))
                .unwrap()
                .id,
            preparation.id,
            "the same preparation however often it is asked"
        );

        provisional.prepared(PathBuf::from("shaman/.worktrees/tidy"));
        assert_eq!(provisional.bar_words(), "Starting");
        assert_eq!(provisional.preparation(ProviderId::new("claude")), None);
        let request = provisional.request();
        assert_eq!(request.preparation_id, Some(preparation.id));
        assert_eq!(
            request.execution_directory.path,
            PathBuf::from("shaman/.worktrees/tidy")
        );
        assert_eq!(
            request.agent_selection, None,
            "nothing chosen, its Agent is left to its Server"
        );
        assert_eq!(provisional.chosen_provider(), None);
    }

    #[test]
    fn a_session_begun_with_an_agent_chosen_names_it_and_prepares_a_worktree_for_its_provider() {
        let chosen = AgentSelection {
            provider: ProviderId::new("codex"),
            ..fable("high")
        };
        let provisional = Provisional::new(
            SessionId::new(),
            PathBuf::from("shaman"),
            "Tidy the build".to_owned(),
            "shaman".to_owned(),
        )
        .in_new_worktree()
        .on(Some(chosen.clone()));
        assert_eq!(
            provisional.chosen_provider(),
            Some(ProviderId::new("codex"))
        );
        assert_eq!(provisional.request().agent_selection, Some(chosen));
        // The Worktree is prepared for the chosen Agent's Provider, whatever
        // its Server's own is.
        let provider = provisional.chosen_provider().expect("chosen");
        assert_eq!(
            provisional
                .preparation(provider)
                .expect("to prepare")
                .provider,
            ProviderId::new("codex")
        );
    }

    #[test]
    fn the_agent_a_session_runs_on_is_kept_once_its_server_holds_it_and_not_before() {
        let kept = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let keeper = kept.clone();
        let mut provisional = Provisional::new(
            SessionId::new(),
            PathBuf::from("shaman"),
            "Tidy the build".to_owned(),
            "shaman".to_owned(),
        )
        .keeping(fable("high"), move |used| keeper.lock().unwrap().push(used));
        // Refused, unanswered and asked again, nothing has begun.
        provisional.progress = Progress::Refused("no".to_owned());
        provisional.ask_again();
        provisional.progress = Progress::MayHaveBegun;
        provisional.replace("Tidy the lint".to_owned());
        assert_eq!(*kept.lock().unwrap(), []);

        let held = shaman_client::testing::session_snapshot(SessionId::new(), 1);
        provisional.made(held.clone());
        assert_eq!(*kept.lock().unwrap(), [fable("high")]);
        assert!(provisional.created.is_some());
        // Seen held again, as by the listing after its answer, it is kept
        // once.
        provisional.made(held);
        assert_eq!(kept.lock().unwrap().len(), 1);
    }

    #[test]
    fn where_an_agent_can_be_chosen_the_selector_stands_in_place_of_the_agent_line() {
        let models = Providers::of(catalog());
        let agent = NewSessionAgent::Agent(fable("high"));
        let known = Known {
            agent: Some(agent_words(&agent, &models, &unlimited())),
            offer: Offer::of(Some(&agent), &models, &unlimited()),
            ..Known::default()
        };
        let at = remembered("shaman");
        let landing = landing(Some(("desk", Some(&at))), &known, None);
        assert_eq!((landing.agent, landing.provider_glyph), (None, None));
        let selector = landing.models.expect("a selector");
        assert_eq!(selector.tiles.len(), 1);
        assert_eq!(selector.tiles[0].name, "Fable 5.2");
        assert_eq!(selector.tiles[0].detail, "Claude · high · default");
        assert!(selector.tiles[0].chosen);

        // Before the catalog is in hand nothing can be chosen, and the line
        // says what the Server says.
        let known = Known {
            agent: Some(agent_words(&agent, &UNCATALOGUED, &unlimited())),
            offer: Offer::of(Some(&agent), &UNCATALOGUED, &unlimited()),
            ..Known::default()
        };
        let landing = super::landing(
            Some(&stands("desk", Some(&at))),
            None,
            &known,
            None,
            Choosing::default(),
        );
        assert_eq!(landing.models, None);
        assert_eq!(landing.agent.as_deref(), Some("Claude · claude-fable-5-2"));
    }

    #[test]
    fn while_it_is_not_known_whether_the_agent_chosen_is_offered_nothing_begins() {
        let at = remembered("shaman");
        let shown = |known: &Known, chosen: Option<&AgentSelection>| {
            super::landing(
                Some(&stands("desk", Some(&at))),
                None,
                known,
                None,
                Choosing {
                    chosen,
                    ..Choosing::default()
                },
            )
        };
        let agent = NewSessionAgent::Agent(fable("medium"));
        let unheard = Known {
            agent: Some(agent_words(&agent, &UNCATALOGUED, &unlimited())),
            ..Known::default()
        };
        let chosen = fable("high");

        let landing = shown(&unheard, Some(&chosen));
        assert!(!landing.can_send);
        let waits = landing.waits.expect("why");
        assert_eq!(
            waits.words,
            "The models are still loading. A session can begin once they have."
        );
        assert!(!waits.failed);
        assert_eq!(waits.own, None);
        assert_eq!(landing.agent, None, "not the server's, which it is not");

        // Nothing chosen, the server gives its own and there is nothing to wait on.
        let landing = shown(&unheard, None);
        assert!(landing.can_send);
        assert_eq!(landing.waits, None);

        // What can't be read is said, and the server's own may be taken.
        let landing = shown(
            &Known {
                unread: Some("its sessions may not be read".to_owned()),
                ..Known::default()
            },
            Some(&chosen),
        );
        assert!(!landing.can_send);
        let waits = landing.waits.expect("why");
        assert_eq!(
            waits.words,
            "Could not load the models here: its sessions may not be read."
        );
        assert!(waits.failed);
        assert_eq!(waits.own.as_deref(), Some("Use the server's own model"));

        // Out of reach is the nearer reason.
        let landing = shown(
            &Known {
                unreachable: true,
                ..unheard.clone()
            },
            Some(&chosen),
        );
        assert_eq!(landing.waits, None);
        assert!(landing.unreachable.is_some() && !landing.can_send);
    }

    #[test]
    fn nothing_is_claimed_of_the_agent_of_a_remote_out_of_reach() {
        let at = remembered("shaman");
        let known = Known {
            agent: Some(agent_words(
                &NewSessionAgent::NoAgent,
                &UNCATALOGUED,
                &unlimited(),
            )),
            ..Known::default()
        };
        assert_eq!(
            landing(Some(("desk", Some(&at))), &known, None)
                .agent
                .as_deref(),
            Some("Agent unavailable")
        );
        for apart in [
            Known {
                unreachable: true,
                ..known.clone()
            },
            Known {
                behind: Some(Behind::Server),
                ..known
            },
        ] {
            assert_eq!(landing(Some(("desk", Some(&at))), &apart, None).agent, None);
        }
    }

    fn health(protocol_version: u32) -> Health {
        Health::new(
            shaman_protocol::ServerIdentity {
                instance_id: Default::default(),
                pid: 1,
                protocol_version,
                build_identity: String::new(),
            },
            shaman_protocol::LifecycleState::Ready,
        )
    }

    #[test]
    fn a_new_worktree_is_prepared_for_the_provider_of_the_agent_a_session_would_get() {
        let current = shaman_protocol::PROTOCOL_VERSION;
        assert_eq!(
            worktree_provider(
                &health(current)
                    .with_new_session_agent_selection(Some(fable("high")))
                    .with_landing_agent_selection(Some(AgentSelection {
                        provider: ProviderId::new("codex"),
                        ..fable("high")
                    }))
            ),
            Some(ProviderId::new("claude"))
        );
        assert_eq!(
            worktree_provider(&health(current).with_landing_agent_selection(Some(fable("high")))),
            None,
            "a Server that says none would serve names no Provider"
        );
    }
}
