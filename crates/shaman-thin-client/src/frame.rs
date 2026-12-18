//! What frames an open Session's screen, whole on each change: the header,
//! the bar above the composer, the composer's state, the Intervention to
//! present and the Prompts queued behind the working Turn; and the
//! Interventions this screen dismissed, and the Prompts it has sent and its
//! Server has yet to be seen holding, which stand in the conversation and
//! among the queued as they are being sent.

use std::{
    collections::HashSet,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use shaman_client_model::{
    remote_access::{self, AboveCeiling},
    subagent_picker::queued_words,
};
use shaman_protocol::{
    Activity, ActivityStatus, CheckoutKind, CheckoutRevision, PromptDelivery, PromptId,
    PromptStatus, PromptWithdrawal, SessionId, SessionSnapshot, SessionStatus, SessionTimestamp,
    WatchSummary,
};

use crate::{
    beginning::{self, Progress, Provisional},
    behind::Behind,
    conversation::{ConversationItem, ItemKind},
    intervention::{self, Intervention, InterventionId, Standing},
    listing::Listed,
    tree::{InTree, Pairings, SUBAGENT, TreeButton},
};

/// Why an open Session is gone, and whether its screen has stepped back to
/// the Session it was pushed over for it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Gone {
    pub why: String,
    pub stepped_back: bool,
}

/// What frames an open Session's screen, whole on each change.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct SessionFrame {
    /// The Session's Title.
    pub title: String,
    /// Where it stands, beneath the Title: "origin · workspace · branch",
    /// the Origin named only where the phone holds more than one Remote.
    pub place: String,
    /// The quiet tags beside the place: the Approval Posture a Subagent was
    /// held to, where its Server lowered what its spawner would have it take,
    /// "Accept edits (capped)"; and what its Remote lets this phone do least
    /// of, "paused", "read-only", "routine limit", where it limits the phone.
    pub tags: Vec<String>,
    /// Said where the Session, or the Remote it is on, is gone.
    pub gone: Option<String>,
    /// The bar above the composer, while the Session is Working or
    /// Monitoring, one of its own Interventions waits out of sight, or one of
    /// a Subagent's beneath it waits.
    pub bar: Option<Bar>,
    /// The composer, where the Session takes Prompts from this phone: none
    /// where it is gone, or is a Subagent's, or its Remote does not let this
    /// phone work with it.
    pub composer: Option<Composer>,
    /// Said at the foot where its Remote does not let this phone work with
    /// the Session: in the composer's place, whose draft is kept, that it may
    /// only be read, or, on any Session already read, that it is kept up to
    /// date no more.
    pub withheld: Option<String>,
    /// The Prompts queued for after the working Turn, oldest first, which
    /// stand at the foot of the conversation.
    pub queued: Vec<QueuedPrompt>,
    /// The Session's own Intervention to present as a sheet: the oldest
    /// pending that this screen has not dismissed, while its Origin answers
    /// and lets this phone answer it.
    pub intervention: Option<Intervention>,
    /// The button in the navigation bar that opens the tree the Session
    /// belongs to, where that tree has Subagents.
    pub tree: Option<TreeButton>,
    /// The watches sheet is available for top-level workspace sessions.
    pub watch_controls: Option<WatchControls>,
    /// The references of every one of the Session's own Interventions still
    /// live, oldest first: presented, dismissed, out of sight on an
    /// Unreachable Origin, or answered and on its way to the Agent, which may
    /// refuse it. What the screen holds of one it no longer lists, such as
    /// answers half given, is let go.
    pub waiting: Vec<String>,
    /// Whether its screen has stepped back to the Session it was pushed
    /// over: it was opened from inside a tree headed on another Server, and
    /// this phone's Pairing with its own Server has ended. A notice of the
    /// window's says so.
    pub stepped_back: bool,
    /// Whether the Session's owning Server is currently reachable (neither
    /// gone nor cut off by a disconnect or an incompatible peer).
    pub server_reachable: bool,
    /// Whether the Session's owning Server currently lets this phone read
    /// Sessions there (true for read-only and higher; false while paused or
    /// gone).
    pub sessions_readable: bool,
}

/// The actions a phone may take while inspecting server-run watches.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct WatchControls {
    pub start: Option<WatchStart>,
    pub can_stop: bool,
    /// Present once the server has answered for the open sheet.
    pub list: Option<WatchList>,
}

/// The run URL field stands only where the phone can start a watch.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct WatchStart {
    pub heading: String,
    pub placeholder: String,
}

/// A snapshot of all server-run watches, including quiet pull requests.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct WatchList {
    pub heading: String,
    pub empty: Option<String>,
    pub rows: Vec<WatchRow>,
    pub detail: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct WatchRow {
    pub id: String,
    pub title: String,
    pub status: String,
    pub started_at: SystemTime,
    pub url: Option<String>,
}

impl From<shaman_protocol::SessionWatches> for WatchList {
    fn from(watches: shaman_protocol::SessionWatches) -> Self {
        Self {
            heading: "Active watches".to_owned(),
            empty: watches
                .watches
                .is_empty()
                .then(|| "No active watches".to_owned()),
            rows: watches
                .watches
                .into_iter()
                .map(|watch| WatchRow {
                    id: watch.id,
                    title: watch.description,
                    status: watch.status,
                    started_at: instant(watch.started_at),
                    url: watch
                        .url
                        .as_deref()
                        .and_then(shaman_client_model::issues::plain::web_url)
                        .map(str::to_owned),
                })
                .collect(),
            detail: watches.detail,
        }
    }
}

/// The bar above the composer: what the Session's work is doing, since when,
/// and the one tap that stops it; or that an Intervention waits on the reader,
/// its own or a Subagent's, and the tap that leads to it.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct Bar {
    pub kind: BarKind,
    /// "Working", "Monitoring", "Approval waiting" or "Questionnaire
    /// waiting", or, while the Agent only waits on its Subagents, which:
    /// "Waiting on 2 subagents", "Waiting on Explorer"; or who beneath it
    /// needs the reader: "Explorer needs approval", "Explorer needs an
    /// answer", "Explorer needs you", "2 subagents need you".
    pub words: String,
    /// When the work began, as its Server gave it, which Swift counts the
    /// elapsed time from: none while an Intervention waits.
    pub since: Option<SystemTime>,
    /// What a Monitoring Session waits on: its one Watch, or how many.
    pub watching: Option<String>,
    /// The tap that stops it, and on a Subagent's Session whatever it
    /// delegated; none where a Subagent cannot be stopped alone.
    pub stop: Option<String>,
    /// The tap that leads to the Intervention waiting, where it may: to the
    /// Session's own dismissed, presenting them again, or to a Subagent's.
    pub review: Option<Review>,
}

/// The bar's "Review", and where it leads.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct Review {
    pub label: String,
    pub opens: ReviewOpens,
}

/// Where the bar's "Review" leads.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum ReviewOpens {
    /// The Session's own Interventions dismissed, which the core's `review`
    /// presents again.
    Interventions,
    /// The Session `session` names, which Swift hands back unread as it
    /// pushes it: the one Subagent whose Intervention waits, where its sheet
    /// presents itself.
    Session { session: String },
    /// The tree the Session belongs to, as its sheet, where several
    /// Subagents' Interventions wait and each entry says what it waits on,
    /// or the one waits on a Server this phone holds no Pairing with.
    Tree,
}

/// What the bar stands for, by which Swift picks its colour and symbol.
#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum BarKind {
    Working,
    Monitoring,
    /// One of the Session's own Interventions waits out of sight, or one of
    /// a Subagent's beneath it waits.
    Waiting,
}

/// The composer at the foot of an open Session.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct Composer {
    /// What the empty field says.
    pub placeholder: String,
    /// The offer a held send makes, while a Turn works: to queue the Prompt
    /// for after it rather than steer it.
    pub queue: Option<String>,
    /// Said above the composer while the Session's Origin is Unreachable,
    /// or it and the phone can no longer work together, naming the side to
    /// update: the composer takes nothing meanwhile.
    pub unreachable: Option<String>,
    /// Said beneath the composer after a send went unanswered: its text is
    /// back in the field, and it may have been sent.
    pub note: Option<String>,
    /// Said above the composer while the Session runs above how far its Remote
    /// lets this phone's work run on its own, so that nothing is sent to it.
    pub above_ceiling: Option<CeilingBanner>,
    /// Whether send is offered: not while a Session being begun waits on its
    /// Server, when the composer takes a draft and delivers nothing, nor
    /// while anything keeps the Session apart, nor while it runs above how far
    /// this phone's work may.
    pub can_send: bool,
}

/// Why nothing is sent to a Session running above how far its Remote lets this
/// phone's work run on its own, and the one tap that brings it down.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct CeilingBanner {
    pub words: String,
    /// "Lower this session to Accept edits", which the core's
    /// `lower_posture` does, asking nothing first. None where the app is too
    /// old to know what to lower it to.
    pub lower: Option<String>,
}

impl From<AboveCeiling> for CeilingBanner {
    fn from(above: AboveCeiling) -> Self {
        Self {
            words: above.words,
            lower: above.lower.map(|lower| lower.label),
        }
    }
}

/// A Prompt queued for after the working Turn: a dashed bubble at the foot.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct QueuedPrompt {
    /// The Prompt, as the core is handed it back.
    pub prompt: String,
    pub text: String,
    /// What it carried beside its text, where it carried anything.
    pub note: Option<String>,
    /// "Queued", or "Sending" while it is on its way.
    pub label: String,
    /// The act that delivers it now, steering the working Turn.
    pub steer_now: Option<String>,
    /// The act that withdraws it.
    pub cancel: Option<String>,
}

/// What an open Session's screen holds of its own beside what its Server
/// says: the Prompts it sent that the Server has yet to be seen holding, and
/// what a send that went unanswered left to say.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Local {
    pub watches: Option<WatchList>,
    pub outgoing: Vec<Outgoing>,
    pub note: Option<String>,
    /// The Prompts a stop would withdraw now, as the Session last read: each
    /// admitted to steer or begin a Turn, and taken by none.
    pub withdrawable: Vec<(PromptId, String)>,
    /// The Prompts a stop whose answer was lost may have withdrawn, whose
    /// text is owed back to the composer once the Server shows one withdrawn.
    pub owed: Vec<(PromptId, String)>,
    /// Every Prompt this screen sent while it stood, so a steer withdrawn
    /// because the Turn it was to steer ended first is owed back here only
    /// where this screen wrote it (ADR 0087). It is held only for as long as
    /// the screen is, and is not kept with the drafts.
    pub sent: HashSet<PromptId>,
    /// The Session's own Interventions pending as it last read, which a
    /// dismissal takes in.
    pub pending: Vec<InterventionId>,
    /// The Interventions swiped away on this screen, which wait behind
    /// "Review" for as long as it stays open.
    pub dismissed: HashSet<InterventionId>,
    /// The Session being begun, until its Server answers with the one it
    /// made: what the screen is drawn from in the meantime.
    pub provisional: Option<Provisional>,
    /// Whether the screen has gone.
    pub closed: bool,
}

/// A Prompt this screen sent, until its Server is seen holding it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Outgoing {
    pub id: PromptId,
    pub text: String,
    pub delivery: PromptDelivery,
    /// Whether its Server has answered that it took it.
    pub answered: bool,
}

impl Local {
    /// Lets go of every Prompt `snapshot` holds, which stands as its Server
    /// says from now on; answers whether any was.
    pub fn held_by(&mut self, snapshot: &SessionSnapshot) -> bool {
        let before = self.outgoing.len();
        self.outgoing
            .retain(|outgoing| !snapshot.prompts.iter().any(|held| held.id == outgoing.id));
        self.outgoing.len() != before
    }

    /// Notes which Prompts a stop would withdraw as `snapshot` stands, and
    /// takes out each owed Prompt it shows settled: answering the text of
    /// those it shows withdrawn, which are owed back to the composer.
    ///
    /// A steer the Session withdrew because the Turn it was to steer ended
    /// first comes back only where it is among [`Self::sent`], since it is
    /// its writer's and not whoever stopped (ADR 0087). So two steers this
    /// device did write come back nowhere, which is the lesser failure than
    /// handing one writer's words to another: one written in an earlier run
    /// of the screen, as what it sent is held only while it stands; and one
    /// the Server holds under an identity this screen never sent, as the
    /// Prompt it restores under a new one after its Agent Selection was
    /// rejected, then promoted from here.
    pub fn reconcile(&mut self, snapshot: &SessionSnapshot) -> Vec<String> {
        self.pending = intervention::pending(snapshot)
            .into_iter()
            .map(|(asked, _)| asked)
            .collect();
        self.withdrawable = snapshot
            .prompts
            .iter()
            .filter(|prompt| {
                prompt.status == PromptStatus::Pending
                    && prompt.delivery == PromptDelivery::Steer
                    && prompt.taken.is_none()
            })
            .map(|prompt| (prompt.id, prompt.text.clone()))
            .collect();
        let mut withdrawn = Vec::new();
        self.owed.retain(|(id, text)| {
            match snapshot.prompts.iter().find(|prompt| prompt.id == *id) {
                // Still waiting: the stop may yet be seen to have taken it.
                Some(prompt)
                    if prompt.status == PromptStatus::Pending && prompt.taken.is_none() =>
                {
                    true
                }
                Some(prompt) => {
                    // A steer the Turn it was to steer ended without taking
                    // is its writer's, and not whoever stopped (ADR 0087).
                    let anothers = matches!(
                        prompt.withdrawal,
                        Some(PromptWithdrawal::TurnEndedFirst { .. })
                    ) && !self.sent.contains(id);
                    if prompt.status == PromptStatus::Cancelled && !anothers {
                        withdrawn.push(text.clone());
                    }
                    false
                }
                None => true,
            }
        });
        withdrawn
    }

    /// Dismisses every Intervention pending now, until the reader asks for
    /// them again.
    pub fn dismiss(&mut self) {
        self.dismissed.extend(self.pending.iter().copied());
    }
}

/// Said beneath the composer after a send went unanswered.
pub(crate) const MAY_HAVE_BEEN_SENT: &str =
    "The server did not answer, so this prompt may have been sent";

/// The id a Prompt stands under in the conversation, before and after its
/// Server holds it.
pub(crate) fn prompt_item_id(id: PromptId) -> String {
    format!("prompt:{id}")
}

/// The Prompt `reference` names, as a queued bubble hands it back.
pub(crate) fn prompt_referenced(reference: &str) -> Option<PromptId> {
    serde_json::from_value(serde_json::Value::String(reference.to_owned())).ok()
}

/// Whether the Provider the Agent of the Session `snapshot` holds runs on
/// takes a steer, as its Remote's catalog, which `listed` carries, says; one
/// not yet read is taken to, as its Server answers for itself.
pub(crate) fn steers(listed: &Listed, snapshot: Option<&SessionSnapshot>) -> bool {
    snapshot
        .and_then(crate::tree::provider)
        .is_none_or(|provider| listed.providers.capabilities(&provider).supports_steer)
}

/// Whether a Prompt sent to the Session `snapshot` holds is queued for after
/// its working Turn rather than steering it: where a Turn works on a
/// Provider that, as `steers` says, takes no steer. Where none works it
/// begins a Turn either way.
pub(crate) fn queues(snapshot: Option<&SessionSnapshot>, steers: bool) -> bool {
    !steers && snapshot.is_some_and(|snapshot| snapshot.working_since().is_some())
}

/// How a Prompt sent now to the Session `snapshot` holds, which `listed`
/// says what the listing knows of, is delivered: queued where [`queues`]
/// says, else as a steer, which begins a Turn where none works.
pub(crate) fn delivery(listed: &Listed, snapshot: Option<&SessionSnapshot>) -> PromptDelivery {
    if queues(snapshot, steers(listed, snapshot)) {
        PromptDelivery::Queue
    } else {
        PromptDelivery::Steer
    }
}

/// Where an open Session lives, as the phone reaches what it names: the
/// Remote it is on, by its key, and the phone's own Pairings, which a
/// Subagent of it on another Server is reached through.
#[derive(Clone, Copy)]
pub(crate) struct Reaching<'a> {
    pub remote: &'a str,
    pub pairings: &'a Pairings,
}

/// What frames a Session on the Remote `reaching` names: its Title and
/// place as the listing and its snapshot last said them, or that it is gone;
/// what its work is doing; and what this screen sent of its own. `cut` says
/// why nothing sent from it goes anywhere for now, where something does: its
/// Origin did not answer the last time it was asked, or it and the phone no
/// longer work together; and `tree` what the tree the Session belongs to
/// says of it.
pub(crate) fn frame_of(
    reaching: Reaching<'_>,
    listed: Option<&Listed>,
    snapshot: Option<&SessionSnapshot>,
    gone: Option<&Gone>,
    local: &Local,
    cut: Option<Cut>,
    tree: &InTree,
) -> SessionFrame {
    let stepped_back = gone.is_some_and(|gone| gone.stepped_back);
    let gone = gone.map(|gone| gone.why.clone());
    let stale = cut.is_some();
    let Some(listed) = listed else {
        return SessionFrame {
            title: String::new(),
            place: String::new(),
            tags: Vec::new(),
            gone: Some(gone.unwrap_or_else(|| GONE_REMOTE.to_owned())),
            bar: None,
            composer: None,
            withheld: None,
            queued: Vec::new(),
            intervention: None,
            tree: None,
            watch_controls: None,
            waiting: Vec::new(),
            stepped_back,
            server_reachable: false,
            sessions_readable: false,
        };
    };
    if let (Some(provisional), None, None) = (&local.provisional, snapshot, &gone) {
        return provisional_frame(provisional, listed, local, cut);
    }
    // A Subagent's Session, which no listing carries, is titled by what its
    // tree says it was asked until it has been read.
    let title = snapshot
        .map(|snapshot| snapshot.title.clone())
        .filter(|title| !title.is_empty())
        .or_else(|| listed.title.clone())
        .or_else(|| tree.title.clone())
        .unwrap_or_default();
    let workspace = listed
        .workspace
        .as_ref()
        .map(|(_, name)| name.clone())
        .or_else(|| {
            snapshot.map(|snapshot| listed.paths.workspace_name(&snapshot.session.workspace))
        });
    // A Subagent's Session is read, not written to, and is named beneath its
    // Title by the Subagent's name and Model. Until it is known to be one, a
    // Session the listing does not carry — one pushed from a Subagent's row —
    // is taken for one, so no composer stands a moment and goes.
    let subagent = tree.subagent
        || snapshot.map_or(listed.title.is_none(), |snapshot| {
            snapshot.session.is_subagent()
        });
    // One a Peer spawned here, opened apart from the Peer's tree, says whose
    // it is, though the tree heading it is not read yet, and though its Peer
    // gave it no name.
    let remote_parent = snapshot
        .and_then(|snapshot| snapshot.session.remote_parent.as_ref())
        .filter(|_| !tree.within);
    let named = tree.named.clone().or_else(|| {
        remote_parent.map(|remote_parent| {
            remote_parent
                .subagent_name
                .clone()
                .unwrap_or_else(|| SUBAGENT.to_owned())
        })
    });
    let from = tree
        .from
        .clone()
        .or_else(|| remote_parent.map(|remote_parent| remote_parent.peer_name.clone()));
    let place = match (named, subagent) {
        (Some(named), true) => subagent_place(named, tree, from, snapshot, listed),
        _ => listed
            .origin
            .iter()
            .cloned()
            .chain(workspace)
            .chain(listed.branch.clone())
            .collect::<Vec<_>>()
            .join(" · "),
    };
    if gone.is_some() {
        return SessionFrame {
            title,
            place,
            tags: Vec::new(),
            gone,
            bar: None,
            composer: None,
            withheld: None,
            queued: Vec::new(),
            intervention: None,
            tree: None,
            watch_controls: None,
            waiting: Vec::new(),
            stepped_back,
            server_reachable: false,
            sessions_readable: false,
        };
    }
    let operates = listed.access.operates();
    let above = above_ceiling(listed, snapshot).filter(|_| operates && !subagent);
    let working = snapshot.is_some_and(|snapshot| snapshot.working_since().is_some());
    let steers = steers(listed, snapshot);
    // Where the working Turn's Provider takes no steer, send queues, so
    // nothing is offered on holding it.
    let queues = queues(snapshot, steers);
    let composer = (!subagent && operates).then(|| Composer {
        placeholder: if queues {
            QUEUE_FOR_AFTER
        } else if working {
            "Steer, or hold send to queue"
        } else {
            "Message"
        }
        .to_owned(),
        queue: (working && !queues).then(|| QUEUE_FOR_AFTER.to_owned()),
        unreachable: cut.and_then(|cut| cut_line(cut, listed)),
        note: local.note.clone(),
        can_send: !stale && above.is_none(),
        above_ceiling: above.clone().map(|above| {
            let mut banner = CeilingBanner::from(above);
            if stale {
                banner.lower = None;
            }
            banner
        }),
    });
    let standing = snapshot.map_or(Standing::None, |snapshot| {
        // Nor does one present itself where this phone may not answer it.
        intervention::standing(snapshot, &local.dismissed, stale || !operates)
    });
    let stops_work = operates && !stale && (!subagent || tree.stoppable);
    let bar_of = |snapshot: &SessionSnapshot| bar(snapshot, stops_work);
    // A Subagent's Intervention never presents itself here: it marks the bar,
    // once the Session's own has been answered or swiped away.
    let beneath = || {
        snapshot
            .and_then(|snapshot| subagents_waiting(snapshot, tree, reaching, stale))
            .map(|(words, opens)| waiting(opens, &words, stops_work))
    };
    let (bar, intervention) = match standing {
        Standing::None => (beneath().or_else(|| snapshot.and_then(bar_of)), None),
        Standing::Presented(intervention) => (snapshot.and_then(bar_of), Some(*intervention)),
        Standing::Waiting {
            review: false,
            words,
        } => (Some(waiting(None, words, stops_work)), None),
        Standing::Waiting {
            review: true,
            words,
        } => (
            beneath()
                .or_else(|| Some(waiting(Some(ReviewOpens::Interventions), words, stops_work))),
            None,
        ),
    };
    // Delegations queued behind a Subagent's work are said on its bar.
    let delegations = queued_words(snapshot.map_or(0, |snapshot| snapshot.queued_delegations));
    let bar = bar.map(|bar| Bar {
        words: match &delegations {
            None => bar.words,
            Some(queued) => format!("{} · {queued}", bar.words),
        },
        // While session state is stale (interrupted, reconnecting, unreachable,
        // incompatible, or refreshing a stalled stream), freeze elapsed time
        // and disable Stop until a fresh snapshot and grant allow them
        // (ADR-0123, Spec #1168, #1187, #1188).
        since: bar.since.filter(|_| !stale),
        // Nor are its Watches stopped where it may not be worked with.
        stop: bar.stop.filter(|_| operates && !stale),
        ..bar
    });
    SessionFrame {
        title,
        place,
        tags: capped(snapshot)
            .into_iter()
            .chain(listed.access.tag())
            .collect(),
        gone,
        bar,
        composer,
        // One not read says why where its conversation would be, and a
        // Subagent's takes no Prompt, so it says only that it is stale,
        // reconnecting, or refreshing.
        withheld: if subagent {
            match cut {
                Some(Cut::Refreshing | Cut::Reconnecting) => {
                    cut.and_then(|cut| cut_line(cut, listed))
                }
                _ => listed.access.why_stale().filter(|_| snapshot.is_some()),
            }
        } else if operates {
            None
        } else {
            withheld_line(listed, snapshot, cut)
        },
        queued: queued(
            snapshot,
            local,
            steers && above.is_none(),
            operates && !stale,
        ),
        intervention,
        tree: tree.button.clone(),
        watch_controls: snapshot
            .filter(|snapshot| {
                !stale
                    && !subagent
                    && listed.access.reads()
                    && !listed
                        .paths
                        .is_sidekick_workspace(&snapshot.session.workspace.path)
            })
            .map(|_| WatchControls {
                start: (operates
                    && above.is_none()
                    && listed
                        .access
                        .allows(shaman_protocol::PeerCapability::ForgeRead))
                .then(|| WatchStart {
                    heading: "Watch a workflow run".to_owned(),
                    placeholder: "GitHub Actions run URL".to_owned(),
                }),
                can_stop: operates,
                list: local.watches.clone(),
            }),
        waiting: snapshot.map_or_else(Vec::new, |snapshot| {
            intervention::live(snapshot)
                .into_iter()
                .map(InterventionId::reference)
                .collect()
        }),
        stepped_back: false,
        server_reachable: !unreachable,
        sessions_readable: listed.access.reads(),
    }
}

/// How the Session `snapshot` holds runs above how far its Remote, as `listed`
/// says, lets this phone's work run on its own, where it does. One whose
/// Server has yet to say what it runs under is left to it to judge.
pub(crate) fn above_ceiling(
    listed: &Listed,
    snapshot: Option<&SessionSnapshot>,
) -> Option<AboveCeiling> {
    let posture = snapshot?.session.approval_posture.as_ref()?;
    listed.access.above_ceiling(&posture.value)
}

/// What stands in the composer's place under a Session its Remote, as `listed`
/// says, does not let this phone work with: what `cut` keeps it apart for, as
/// nothing else there would say so; or that it is kept up to date no more,
/// where it was read; or that it may only be read. One that cannot be read
/// and was not says why where its conversation would be.
fn withheld_line(
    listed: &Listed,
    snapshot: Option<&SessionSnapshot>,
    cut: Option<Cut>,
) -> Option<String> {
    if let Some(line) = cut.and_then(|cut| cut_line(cut, listed)) {
        return Some(line);
    }
    if listed.access.reads() {
        return listed.access.why_not_operated();
    }
    snapshot.and_then(|_| listed.access.why_stale())
}

/// The Approval Posture the Subagent `snapshot` holds was held to, where its
/// Server lowered what its spawner would have it take.
fn capped(snapshot: Option<&SessionSnapshot>) -> Option<String> {
    let posture = snapshot?.session.approval_posture.as_ref()?;
    posture
        .clamped
        .then(|| remote_access::capped_posture_words(&posture.value))
}

/// What a Subagent's header says beneath its Title: its name and Model;
/// where it works, where that differs from where the Session that spawned
/// it works or it stands on a linked Worktree's branch, with that branch;
/// and, opened apart from the tree of the Peer whose it is, whose.
fn subagent_place(
    named: String,
    tree: &InTree,
    from: Option<String>,
    snapshot: Option<&SessionSnapshot>,
    listed: &Listed,
) -> String {
    let branch = snapshot.and_then(|snapshot| linked_branch(snapshot, listed));
    let place = (tree.place_differs || branch.is_some())
        .then(|| tree.place.as_ref().map(|place| place.words.clone()))
        .flatten();
    std::iter::once(named)
        .chain(place)
        .chain(branch)
        .chain(from.map(|peer| format!("from {peer}")))
        .collect::<Vec<_>>()
        .join(" · ")
}

/// The branch the linked Worktree `snapshot`'s Session works in stands on,
/// as the Server it lives on last read it: none where it works in the main
/// Worktree, its HEAD is detached, or the Server has said nothing of it.
fn linked_branch(snapshot: &SessionSnapshot, listed: &Listed) -> Option<String> {
    let association = snapshot
        .session
        .checkout
        .as_ref()
        .filter(|association| association.kind == CheckoutKind::Linked)?;
    match &listed
        .checkouts
        .iter()
        .find(|checkout| checkout.association.id == association.id)?
        .revision
    {
        Some(CheckoutRevision::Branch { name, .. }) => Some(name.clone()),
        _ => None,
    }
}

/// What a send queuing for after the working Turn says: the offer on
/// holding send, or the empty field where send itself queues.
const QUEUE_FOR_AFTER: &str = "Queue for after this turn";

/// What frames a Session being begun, until its Server is seen holding it:
/// its Prompt's first line as the Title, and a bar reading "Creating
/// worktree" while a new Worktree is prepared and "Starting" after, with no
/// elapsed time and no Stop, while it waits; once refused, or unanswered
/// so that it may have begun, no bar, its row standing in the conversation,
/// and a composer whose Prompt is written instead.
fn provisional_frame(
    provisional: &Provisional,
    listed: &Listed,
    local: &Local,
    cut: Option<Cut>,
) -> SessionFrame {
    let starting = provisional.starting();
    let withheld = listed.access.why_not_operated();
    SessionFrame {
        title: provisional.title(),
        place: provisional.place.clone(),
        tags: listed.access.tag().into_iter().collect(),
        gone: None,
        bar: starting.then(|| Bar {
            kind: BarKind::Working,
            words: provisional.bar_words().to_owned(),
            since: None,
            watching: None,
            stop: None,
            review: None,
        }),
        composer: withheld.is_none().then(|| Composer {
            placeholder: if starting {
                "Message"
            } else {
                "Write a new prompt instead"
            }
            .to_owned(),
            queue: None,
            unreachable: cut.and_then(|cut| cut_line(cut, listed)),
            note: local.note.clone(),
            above_ceiling: None,
            can_send: !starting && cut.is_none(),
        }),
        withheld: withheld.map(|words| cut.and_then(|cut| cut_line(cut, listed)).unwrap_or(words)),
        queued: Vec::new(),
        intervention: None,
        waiting: Vec::new(),
        tree: None,
        watch_controls: None,
        stepped_back: false,
        server_reachable: cut.is_none(),
        sessions_readable: listed.access.reads(),
    }
}

/// What the bar of a Session being begun reads until its Server answers.
pub(crate) const STARTING: &str = "Starting";

/// The id the row a beginning refused, or never answered, stands as is
/// under.
pub(crate) const REFUSED: &str = "refused";

/// The conversation of a Session being begun: its Prompt as a bubble, marked
/// as sending until its Server answers, and the row a refusal, or an answer
/// that never came, stands as.
pub(crate) fn provisional_items(provisional: &Provisional) -> Vec<ConversationItem> {
    let mut items = vec![ConversationItem {
        id: prompt_item_id(provisional.prompt.id),
        kind: ItemKind::UserMessage {
            text: provisional.prompt.text.clone(),
            note: None,
            sending: provisional.starting(),
        },
    }];
    /// The row a beginning not made stands as.
    struct Row {
        words: String,
        may_have_begun: bool,
        /// Whether asking again may make it.
        again: bool,
    }
    let row = match &provisional.progress {
        Progress::Starting => None,
        Progress::Refused(why) => Some(Row {
            words: beginning::refused_words(why),
            may_have_begun: false,
            again: true,
        }),
        Progress::Forbidden(why) => Some(Row {
            words: beginning::refused_words(why),
            may_have_begun: false,
            again: false,
        }),
        Progress::MayHaveBegun => Some(Row {
            words: beginning::MAYBE_BEGUN.to_owned(),
            may_have_begun: true,
            again: true,
        }),
    };
    if let Some(Row {
        words,
        may_have_begun,
        again,
    }) = row
    {
        items.push(ConversationItem {
            id: REFUSED.to_owned(),
            kind: ItemKind::Refused {
                words,
                may_have_begun,
                try_again: again.then(|| "Try again".to_owned()),
            },
        });
    }
    items
}

/// The bar while an Intervention waits on the reader out of sight: orange,
/// saying `words` of it, with "Review" where it `opens` something, and Stop
/// where `stops_work`.
fn waiting(opens: Option<ReviewOpens>, words: &str, stops_work: bool) -> Bar {
    Bar {
        kind: BarKind::Waiting,
        words: words.to_owned(),
        since: None,
        watching: None,
        stop: stops_work.then(|| "Stop".to_owned()),
        review: opens.map(|opens| Review {
            label: intervention::REVIEW.to_owned(),
            opens,
        }),
    }
}

/// What the bar says while Interventions wait in the Subagents beneath
/// `snapshot`'s Session, on the Remote `reaching` names, and where its Review
/// leads: the one Subagent waiting by its name, pushed, or several by how
/// many, in the tree. Nothing is reviewed on an Unreachable Origin, as no
/// answer would go anywhere.
fn subagents_waiting(
    snapshot: &SessionSnapshot,
    tree: &InTree,
    Reaching { remote, pairings }: Reaching<'_>,
    unreachable: bool,
) -> Option<(String, Option<ReviewOpens>)> {
    let waiting = intervention::owing(snapshot);
    let (words, opens) = match waiting.as_slice() {
        [] => return None,
        [one] => {
            let session_id = &one.session_id;
            // One on another Server opens there where the phone holds a
            // Pairing with it, matched by its key; on one it holds none
            // with, it opens nothing, and the tree says where it waits.
            let opens = pairings.reach(one.naming(remote)).opens();
            let named = opens
                .as_ref()
                .and_then(|opens| tree.names.iter().find(|named| named.opens == *opens))
                .map(|named| named.name.as_str())
                .or_else(|| {
                    snapshot
                        .activities
                        .iter()
                        .find_map(|activity| match activity {
                            Activity::Subagent {
                                session_id: spawned,
                                name,
                                ..
                            } if spawned == session_id => Some(name.as_str()),
                            _ => None,
                        })
                })
                .map(|name| name.split_whitespace().collect::<Vec<_>>().join(" "))
                .filter(|name| !name.is_empty())
                .unwrap_or_else(|| "A subagent".to_owned());
            (
                format!("{named} needs {}", one.owed.needs()),
                opens.map_or(ReviewOpens::Tree, |session| ReviewOpens::Session {
                    session,
                }),
            )
        }
        several => (
            format!("{} subagents need you", several.len()),
            ReviewOpens::Tree,
        ),
    };
    Some((words, (!unreachable).then_some(opens)))
}

/// Said where the Remote a Session was opened on is no longer held.
pub(crate) const GONE_REMOTE: &str =
    "This phone is no longer paired with the server this session is on";

/// Why nothing sent from an open Session's screen goes anywhere for now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Cut {
    /// Connection interrupted (< 1 s) or awaiting a fresh authoritative wake
    /// snapshot: silent stale state (no banner yet, stale controls disabled
    /// immediately).
    Interrupted,
    /// Connection interrupted >= 1 s without usable progress yet: subdued
    /// `"Reconnecting"` indication.
    Reconnecting,
    /// Its Origin is Unreachable.
    Unreachable,
    /// Its Origin and the phone no longer work together, until the side
    /// behind is updated.
    Behind(Behind),
    /// This single Session stream fell silent past its silence timeout
    /// (including keepalives) and is refreshing from a fresh snapshot.
    Refreshing,
}

/// Said above the composer while `cut` keeps the Session apart, naming its
/// Origin where the phone names Origins at all. Returns `None` during the
/// brief (< 1 s) silent handoff window.
fn cut_line(cut: Cut, listed: &Listed) -> Option<String> {
    let named = listed.origin.as_deref().unwrap_or("The server");
    match cut {
        Cut::Interrupted => None,
        Cut::Reconnecting => Some("Reconnecting".to_owned()),
        Cut::Unreachable => Some(format!(
            "{named} is unreachable. Nothing sent goes anywhere until it answers."
        )),
        Cut::Behind(behind) => Some(behind.composer_line(named)),
        Cut::Refreshing => Some("Refreshing session".to_owned()),
    }
}

/// The bar, while the Session is Working, or else Monitoring. Stop stops a
/// Session's Watches whatever it is, and its work where `stops_work`.
fn bar(snapshot: &SessionSnapshot, stops_work: bool) -> Option<Bar> {
    let (kind, words, since, watching, stop) = if let Some(since) = snapshot.working_since() {
        (
            BarKind::Working,
            working_words(snapshot),
            since,
            None,
            stops_work,
        )
    } else {
        let since = snapshot.monitoring_since()?;
        (
            BarKind::Monitoring,
            "Monitoring".to_owned(),
            since,
            watching(&snapshot.watches),
            true,
        )
    };
    Some(Bar {
        kind,
        words,
        since: Some(instant(since)),
        watching,
        stop: stop.then(|| "Stop".to_owned()),
        review: None,
    })
}

/// What a Working Session's bar says: "Working", or, once its Turn has
/// settled with Subagents still at work or while its Turn's only work is its
/// Agent's wait on them, which it waits on: the one by its name, several by
/// how many.
fn working_words(snapshot: &SessionSnapshot) -> String {
    if snapshot.session.status == SessionStatus::Active && !snapshot.only_waiting_on_subagents() {
        return "Working".to_owned();
    }
    let mut seen = Vec::<SessionId>::new();
    let working = snapshot
        .activities
        .iter()
        .filter_map(|activity| match activity {
            Activity::Subagent {
                status: ActivityStatus::Active,
                session_id,
                name,
                ..
            } => Some((*session_id, name)),
            _ => None,
        })
        .filter(|(session_id, _)| {
            let new = !seen.contains(session_id);
            seen.push(*session_id);
            new
        })
        .map(|(_, name)| name.split_whitespace().collect::<Vec<_>>().join(" "))
        .collect::<Vec<_>>();
    match working.as_slice() {
        [one] if !one.is_empty() => format!("Waiting on {one}"),
        [_] => "Waiting on 1 subagent".to_owned(),
        [] => "Waiting on subagents".to_owned(),
        several => format!("Waiting on {} subagents", several.len()),
    }
}

/// What a Monitoring Session waits on, as the Working Indicator names it:
/// its one Watch by its description, or several by how many.
fn watching(watches: &[WatchSummary]) -> Option<String> {
    match watches {
        [] => None,
        [watch] => Some(watch.description.clone()),
        several => Some(format!("{} watches", several.len())),
    }
}

/// The Prompts queued for after the working Turn, oldest first, and then
/// those this screen is sending to be queued, offered to steer with now
/// where the Provider, as `steers` says, takes a steer, and each to withdraw,
/// where this phone `operates` the Session at all.
fn queued(
    snapshot: Option<&SessionSnapshot>,
    local: &Local,
    steers: bool,
    operates: bool,
) -> Vec<QueuedPrompt> {
    let mut held = snapshot
        .into_iter()
        .flat_map(|snapshot| &snapshot.prompts)
        .filter(|prompt| {
            prompt.status == PromptStatus::Pending && prompt.delivery == PromptDelivery::Queue
        })
        .collect::<Vec<_>>();
    held.sort_by_key(|prompt| prompt.admission_order);
    held.into_iter()
        .map(|prompt| QueuedPrompt {
            prompt: prompt.id.to_string(),
            text: prompt.text.clone(),
            note: crate::conversation::carried(prompt.attachments.len(), &prompt.skill_invocations),
            label: "Queued".to_owned(),
            // Steering with it now is never offered where its Provider takes
            // no steer, whether or not a Turn works.
            steer_now: (steers && operates).then(|| "Steer now".to_owned()),
            cancel: operates.then(|| "Cancel".to_owned()),
        })
        .chain(
            local
                .outgoing
                .iter()
                .filter(|outgoing| outgoing.delivery == PromptDelivery::Queue)
                .map(|outgoing| QueuedPrompt {
                    prompt: outgoing.id.to_string(),
                    text: outgoing.text.clone(),
                    note: None,
                    label: "Sending".to_owned(),
                    steer_now: None,
                    cancel: None,
                }),
        )
        .collect()
}

/// `items`, with each Prompt this screen is sending to steer or begin a Turn
/// at their foot, as a bubble marked as sending until its Server answers.
pub(crate) fn with_outgoing(
    mut items: Vec<ConversationItem>,
    local: &Local,
) -> Vec<ConversationItem> {
    items.extend(
        local
            .outgoing
            .iter()
            .filter(|outgoing| outgoing.delivery != PromptDelivery::Queue)
            .map(|outgoing| ConversationItem {
                id: prompt_item_id(outgoing.id),
                kind: ItemKind::UserMessage {
                    text: outgoing.text.clone(),
                    note: None,
                    sending: !outgoing.answered,
                },
            }),
    );
    items
}

fn instant(timestamp: SessionTimestamp) -> SystemTime {
    UNIX_EPOCH + Duration::from_millis(timestamp.0)
}

#[cfg(test)]
mod access_tests;
#[cfg(test)]
mod tests;
