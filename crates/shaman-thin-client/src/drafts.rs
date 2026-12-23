//! Each composer's unsent text, by the Session it is written in, and the
//! Landing's under a key of its own, kept from one run to the next.
//!
//! Swift reads a draft when its screen appears and hands the core each change.
//! What the core puts back is text it took away: a Prompt whose send failed, or
//! one an interrupt withdrew, which stands ahead of anything written meanwhile.
//! That is the one change the core makes on its own, and it always wins: each
//! is a new version, which the core tells Swift of with the text given back at
//! it, and a change Swift hands in written over an older version has what was
//! given back since kept ahead of it, however many keystrokes reach the core
//! before Swift hears.
//!
//! A draft is the device's, one however many windows show its composer
//! (ADR-0089). Each field holds its own text while it stands: told of what was
//! given back, it puts that ahead of its own text, and it is told whether the
//! text kept was last written in its own window, so that a screen shown again
//! takes what another screen of that window wrote and never another window's
//! typing. What is kept is whichever was written last.
//!
//! Every draft is kept as its text in one file of the core's directory,
//! written a moment after the last change, at once as an answer changes it,
//! and at once as the app leaves the front, so it is there after iOS ends the
//! process. A Prompt on its way is kept in its composer's draft, ahead of what
//! is written there, until its Server answers: so the text of one whose answer
//! never came is in the composer the next run, saying it may have been sent,
//! as one given back unanswered says it.
//!
//! A draft is dropped as its Prompt is answered, as the Remote it was written
//! for is no longer held — the Landing's, for the Remote the Landing stood at
//! as it was written — and as its Session is absent from a listing its Remote
//! answered with, asked after the draft was last written, once a listing has
//! held a Session being begun; a Remote that does not answer drops nothing.
//! Nothing is kept for a Remote no longer held, and nothing dropped is told to
//! Swift, so the core never puts text into a field being edited. What was given
//! back outlives the drop for as long as the app runs, so a field up as its
//! Session or its Remote goes still hears of the Prompt that failed for it.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use serde::{Deserialize, Serialize};
use shaman_protocol::{PromptDelivery, PromptId, SessionId};
use tokio::sync::{Notify, watch};

/// The file of drafts in the core's directory.
pub(crate) const DRAFTS_FILE: &str = "drafts.json";

/// A composer's draft as Swift holds it: its text, and the version of it the
/// core last told of, which Swift hands back with each change.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct Draft {
    pub text: String,
    pub version: u64,
    /// The text the core gave back at each of the latest versions, oldest
    /// first: a field puts each given back above the version it holds ahead
    /// of its own text, the latest first.
    pub given: Vec<GivenBack>,
    /// Whether `text` was last written in the window asking, or in none this
    /// run: a field shown again takes it only then.
    pub written_here: bool,
}

impl Default for Draft {
    /// An empty draft, which no window wrote.
    fn default() -> Self {
        Self {
            text: String::new(),
            version: 0,
            given: Vec::new(),
            written_here: true,
        }
    }
}

/// Text the core gave back to a composer, at the version it made.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct GivenBack {
    pub version: u64,
    pub text: String,
}

/// How many of the latest Prompts given back a draft tells of.
pub(crate) const GIVEN_TOLD: usize = 16;

/// One composer's draft as the core holds it.
#[derive(Clone, Debug, Default)]
pub(crate) struct Held {
    text: String,
    version: u64,
    /// The text given back at each of the latest versions, which a field may
    /// not have heard of yet.
    given: Vec<Given>,
    /// The window that last wrote it, where one has this run.
    by: Option<u64>,
    /// The latest version each writer has written over, by its window, so
    /// that what was given back is owed to a writer only until it caught up.
    heard: HashMap<Option<u64>, u64>,
    /// The Prompts taken from it and on their way, kept ahead of its text
    /// until their Server answers.
    sending: Vec<OnItsWay>,
    /// When it was last changed in this run; none where it is as the file
    /// kept it.
    touched: Option<Instant>,
    /// The Remote it was written for, by its key, where its key names none:
    /// the Landing's, written where the Landing stood.
    remote: Option<String>,
    /// Whether what it holds may have been sent already: given back from a
    /// send whose answer never came, or on its way as the app was ended.
    maybe_sent: bool,
    /// An uncertain existing-Session prompt returned to the composer and
    /// eligible for an explicit unchanged retry with its original request ID
    /// and delivery choice (Spec #1168 Phase 2, #1180).
    uncertain: Option<UncertainPrompt>,
    /// In-memory handoff for the brief step where a window empties its
    /// composer (`set_draft("", version)`) right before calling
    /// `send`/`queue`. Scoped to the window that emptied so a simultaneous
    /// window's echo or typing in that gap cannot wipe the pending retry
    /// identity. Never persisted to disk.
    emptied_uncertain: Option<EmptiedUncertain>,
}

/// In-memory handoff of an uncertain prompt across a window's `set_draft("")`
/// -> `send`/`queue` sequence, scoped to the window that emptied its field.
#[derive(Clone, Debug)]
struct EmptiedUncertain {
    by: Option<u64>,
    prompt: UncertainPrompt,
}

/// How the user asked to deliver a Prompt on an existing Session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RequestedDelivery {
    /// An explicit delivery choice made while both Steer and Queue were
    /// offered (or an explicit `queue()` call): only matches an uncertain
    /// prompt with this exact delivery; a different delivery starts a new
    /// prompt.
    Explicit(PromptDelivery),
    /// The sole Send action when the composer offered no separate Queue choice
    /// (idle, pre-snapshot, or a working Turn on a Provider that takes no
    /// steer): on an unchanged retry, reconstructs the preserved uncertain
    /// prompt's original delivery choice and ID; otherwise delivers as the
    /// carried default.
    Default(PromptDelivery),
}

impl RequestedDelivery {
    fn fallback(self) -> PromptDelivery {
        match self {
            Self::Explicit(delivery) | Self::Default(delivery) => delivery,
        }
    }
}

/// One existing-Session prompt whose delivery outcome is not yet confirmed,
/// persisted with its original identity, content, delivery choice, and
/// Remote/Session association so an explicit unchanged retry reconstructs the
/// identical `AdmitPromptRequest` (Spec #1168 Phase 2, #1180).
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub(crate) struct UncertainPrompt {
    pub id: PromptId,
    pub text: String,
    pub delivery: PromptDelivery,
    pub remote: String,
    pub session_id: SessionId,
}

impl UncertainPrompt {
    /// Whether this persisted record belongs to the Session `key` names and
    /// carries a known delivery choice and non-empty prompt content.
    fn is_valid_for(&self, key: &str) -> bool {
        let Some((remote, session_id)) = crate::listing::referenced(key) else {
            return false;
        };
        self.remote == remote
            && self.session_id == session_id
            && self.delivery != PromptDelivery::Unknown
            && !self.text.trim().is_empty()
    }

    /// Whether an explicit send of `(remote, session_id, text, requested)` is
    /// an exact unchanged retry of this prompt.
    fn matches(
        &self,
        remote: &str,
        session_id: SessionId,
        text: &str,
        requested: RequestedDelivery,
    ) -> bool {
        let delivery_matches = match requested {
            RequestedDelivery::Explicit(delivery) => self.delivery == delivery,
            RequestedDelivery::Default(_) => true,
        };
        self.remote == remote
            && self.session_id == session_id
            && self.text == text
            && delivery_matches
            && self.delivery != PromptDelivery::Unknown
    }
}

/// An existing-Session prompt prepared for delivery: its tracking handle,
/// its persisted identity and parameters, and what to restore if persisting
/// `drafts.json` fails or is interrupted before network delivery starts.
#[derive(Clone, Debug)]
pub(crate) struct PreparedPrompt {
    pub sent: Sent,
    pub prompt: UncertainPrompt,
    pub was_uncertain: bool,
    restored: Option<UncertainPrompt>,
    prior_maybe_sent: bool,
}

/// Text given back to a composer, at the version it made.
#[derive(Clone, Debug)]
struct Given {
    version: u64,
    text: String,
    /// The Remote it had been sent to, where the composer's key names none.
    remote: Option<String>,
}

/// Whether the composer `key` names is written for whichever Remote the Landing
/// stands at, as the Landing's is, and no Session's.
fn names_no_remote(key: &str) -> bool {
    crate::listing::referenced(key).is_none()
}

/// A Prompt on its way from a composer.
#[derive(Clone, Debug)]
struct OnItsWay {
    sent: Sent,
    text: String,
    /// The Remote it went to, where the composer's key names none.
    remote: Option<String>,
    /// Whether its Server refused it, so that it surely was not sent: kept
    /// all the same while it stands refused, as it may be sent again.
    refused: bool,
    /// For an existing-Session prompt (never a Landing session start), its
    /// original identity, content, delivery choice, and Remote/Session
    /// association persisted before possible delivery.
    prompt: Option<UncertainPrompt>,
}

impl Held {
    /// The draft as a field of the window `window` is told it.
    pub fn draft_for(&self, window: Option<u64>) -> Draft {
        Draft {
            text: self.text.clone(),
            version: self.version,
            given: self
                .given
                .iter()
                .map(|given| GivenBack {
                    version: given.version,
                    text: given.text.clone(),
                })
                .collect(),
            written_here: self.by.is_none() || self.by == window,
        }
    }

    /// What the file keeps of it: existing-Session prompts on their way are
    /// kept in `pending` distinct from later typing in `text`, while Landing
    /// prompts (whose session-start retries are kept separately) fold into
    /// `text` as before.
    fn kept(&self) -> KeptDraft {
        let mut text = self.text.clone();
        let mut pending = Vec::new();
        let mut landing_sending = false;
        for on in &self.sending {
            match &on.prompt {
                Some(prompt) => {
                    if !on.refused {
                        pending.push(prompt.clone());
                    }
                }
                None => {
                    text = ahead(&on.text, &text);
                    if !on.refused {
                        landing_sending = true;
                    }
                }
            }
        }
        let uncertain = self
            .uncertain
            .clone()
            .filter(|prompt| self.text.trim() == prompt.text);
        KeptDraft {
            text,
            remote: self
                .remote
                .clone()
                .or_else(|| self.sending.iter().rev().find_map(|on| on.remote.clone())),
            maybe_sent: self.maybe_sent
                || uncertain.is_some()
                || !pending.is_empty()
                || landing_sending,
            uncertain,
            pending,
        }
    }

    /// Drops any preserved uncertain prompt identity once the composer text
    /// no longer matches its original content.
    fn clear_mismatched_uncertain(&mut self) {
        if self
            .uncertain
            .as_ref()
            .is_some_and(|uncertain| self.text.trim() != uncertain.text)
        {
            self.uncertain = None;
        }
    }

    /// Empties it without a word to Swift, as a draft dropped is. What was
    /// given back stays told of, here alone and never in the file: a field
    /// that gave its text up to a send may not have heard yet that the send
    /// failed, and holds it nowhere else.
    fn dropped(&mut self) {
        self.text.clear();
        self.sending.clear();
        self.remote = None;
        self.maybe_sent = false;
        self.uncertain = None;
        self.emptied_uncertain = None;
    }
}

/// A draft as the file keeps it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
struct KeptDraft {
    /// Unsent composer text (later typing, kept distinct from pending
    /// existing-Session sends in `pending`). For Landing drafts and legacy
    /// drafts without `uncertain`/`pending`, this holds the draft text.
    #[serde(default)]
    text: String,
    /// The Remote it was written for, by its key, where its key names none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    remote: Option<String>,
    /// Whether it may have been sent already.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    maybe_sent: bool,
    /// An uncertain existing-Session prompt returned to the composer and
    /// eligible for an explicit unchanged retry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    uncertain: Option<UncertainPrompt>,
    /// Existing-Session prompts currently in flight, persisted before
    /// possible delivery and kept distinct from any later typing in `text`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pending: Vec<UncertainPrompt>,
}

impl KeptDraft {
    fn is_empty(&self) -> bool {
        self.text.trim().is_empty() && self.uncertain.is_none() && self.pending.is_empty()
    }
}

/// Reconstructs an in-memory [`Held`] draft from one persisted in `drafts.json`,
/// preserving legacy draft text without claiming an old ID and never
/// auto-sending pending prompts on relaunch.
fn load_kept(key: &str, kept: KeptDraft) -> Held {
    let KeptDraft {
        text,
        remote,
        maybe_sent,
        uncertain,
        pending,
    } = kept;
    let valid_pending: Vec<UncertainPrompt> = pending
        .into_iter()
        .filter(|prompt| prompt.is_valid_for(key))
        .collect();
    let valid_uncertain = uncertain.filter(|prompt| prompt.is_valid_for(key));

    if !valid_pending.is_empty() {
        let later_typing_empty = text.trim().is_empty();
        // Keep both any pending prompt(s) and later typing so nothing typed is
        // lost across termination, without auto-sending on relaunch.
        let combined = valid_pending
            .iter()
            .fold(text, |written, prompt| ahead(&prompt.text, &written));
        // Only a single pending prompt with no later typing mixed into the
        // composer text is eligible for an explicit unchanged retry by ID.
        let retryable = (later_typing_empty && valid_pending.len() == 1)
            .then(|| valid_pending.into_iter().next())
            .flatten();
        return Held {
            text: combined,
            remote,
            maybe_sent: true,
            uncertain: retryable,
            ..Held::default()
        };
    }

    let retryable = valid_uncertain.filter(|prompt| text.trim() == prompt.text);
    Held {
        text,
        remote,
        maybe_sent: maybe_sent || retryable.is_some(),
        uncertain: retryable,
        ..Held::default()
    }
}

/// A Prompt taken from a composer and on its way, kept in its draft until its
/// Server answers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Sent(u64);

/// Every composer's draft, held for the core's life and kept in its
/// directory.
#[derive(Clone, Default)]
pub(crate) struct Drafts {
    shared: Arc<Shared>,
}

#[derive(Default)]
struct Shared {
    held: Mutex<HashMap<String, watch::Sender<Held>>>,
    /// The last Prompt on its way marked.
    sent: AtomicU64,
    /// The Remotes held, by key, once the core has said which: nothing is
    /// kept for another.
    remotes: Mutex<Option<HashSet<String>>>,
    /// The Sessions being begun, by key, which no listing drops a draft of
    /// until one has held them.
    beginning: Mutex<HashSet<String>>,
    /// Where they are kept, where they are: none in a test of what is held
    /// alone.
    kept: Option<Kept>,
}

/// The file the drafts are kept in, and what writes it.
struct Kept {
    path: PathBuf,
    /// Told of each change to be kept.
    changed: Notify,
    /// Held through each write, so a later write never lands under an
    /// earlier one.
    writing: Mutex<()>,
}

impl Drafts {
    /// The drafts kept in `directory`, each change written once `after` has
    /// passed without another, on `runtime`. A file that cannot be read keeps
    /// nothing: no draft is worth refusing to open over.
    pub fn open(directory: &Path, after: Duration, runtime: &tokio::runtime::Handle) -> Self {
        let path = directory.join(DRAFTS_FILE);
        let read: BTreeMap<String, KeptDraft> =
            shaman_pairing::read_records(&path).unwrap_or_else(|error| {
                tracing::warn!("the drafts kept were not read: {error:#}");
                BTreeMap::new()
            });
        let held = read
            .into_iter()
            .map(|(key, kept)| {
                let held = load_kept(&key, kept);
                (key, watch::Sender::new(held))
            })
            .collect();
        let shared = Arc::new(Shared {
            held: Mutex::new(held),
            kept: Some(Kept {
                path,
                changed: Notify::new(),
                writing: Mutex::new(()),
            }),
            ..Shared::default()
        });
        runtime.spawn(write_behind(shared.clone(), after));
        Self { shared }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, watch::Sender<Held>>> {
        self.shared
            .held
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
    }

    /// The draft of the composer `key` names, made empty where it has none.
    fn of(&self, key: &str) -> watch::Sender<Held> {
        self.lock()
            .entry(key.to_owned())
            .or_insert_with(|| watch::Sender::new(Held::default()))
            .clone()
    }

    /// Has what changed written a moment from now, once nothing more has.
    fn changed(&self) {
        if let Some(kept) = &self.shared.kept {
            kept.changed.notify_one();
        }
    }

    /// Writes every draft now: as the app leaves the front, as an answer
    /// changes what is kept, and before Swift is told no act is under way.
    pub fn write_now(&self) {
        self.shared.write();
    }

    /// Writes every draft atomically on a blocking thread and returns any I/O
    /// error, so an existing-Session prompt is persisted before network
    /// delivery can begin.
    pub async fn persist_now(&self) -> anyhow::Result<()> {
        let shared = self.shared.clone();
        tokio::task::spawn_blocking(move || shared.write_checked())
            .await
            .map_err(|error| anyhow::anyhow!("the drafts write did not finish: {error}"))?
    }

    /// The draft of the composer `key` names, empty where it has none, as
    /// no window asks for it.
    #[cfg(test)]
    pub fn get(&self, key: &str) -> Draft {
        self.get_for(key, None)
    }

    /// The draft of the composer `key` names as the window `window` is
    /// told it.
    pub fn get_for(&self, key: &str, window: Option<u64>) -> Draft {
        self.of(key).borrow().draft_for(window)
    }

    /// Whether what the composer `key` names holds may have been sent
    /// already, which its screen says beside it.
    pub fn maybe_sent(&self, key: &str) -> bool {
        let held = self.of(key);
        let held = held.borrow();
        held.maybe_sent || held.uncertain.is_some()
    }

    /// The draft of the composer `key` names, told again each time the core
    /// changes it on its own, which Swift is to take into the field.
    pub fn changes(&self, key: &str) -> watch::Receiver<Held> {
        self.of(key).subscribe()
    }

    /// [`Self::set_for`] for a composer whose key names its Remote.
    #[cfg(test)]
    pub fn set(&self, key: &str, text: String, seen: u64) {
        self.set_for(key, text, seen, None, None);
    }

    /// Holds `text`, written over the version `seen` of the draft, as the
    /// draft of the composer `key` names. Where the core has given text back
    /// since `seen`, it stands ahead of `text`, and Swift is told. Where the
    /// key names no Remote, it is written for the one `remote` names by its
    /// key, as the Landing's is written for where the Landing stands; emptied,
    /// it is written for none, and what it held is no longer said to have
    /// maybe been sent. It was written in the window `by`, where one wrote it.
    pub fn set_for(
        &self,
        key: &str,
        text: String,
        seen: u64,
        remote: Option<String>,
        by: Option<u64>,
    ) {
        self.of(key).send_if_modified(|held| {
            held.touched = Some(Instant::now());
            held.by = by;
            let seen = held.heard.get(&by).map_or(seen, |heard| seen.max(*heard));
            held.heard.insert(by, seen);
            let unseen = held
                .given
                .iter()
                .filter(|given| given.version > seen)
                .map(|given| given.text.clone())
                .collect::<Vec<_>>();
            let told = if unseen.is_empty() {
                // What was given back stays told of: another window's field
                // may not have heard of it yet.
                held.text = text;
                // Swift's own change: it holds it already.
                false
            } else {
                // Each is put ahead in turn, so the latest stands first.
                held.text = unseen
                    .into_iter()
                    .fold(text, |written, given| ahead(&given, &written));
                true
            };
            if held.text.trim().is_empty() {
                held.remote = None;
                held.maybe_sent = false;
                if let Some(uncertain) = held.uncertain.take() {
                    held.emptied_uncertain = Some(EmptiedUncertain {
                        by,
                        prompt: uncertain,
                    });
                }
            } else {
                // Only the window that emptied its field invalidates its own
                // handoff by writing non-empty text (clear + type/paste).
                // Another window echoing the unchanged uncertain prompt or
                // typing concurrently must not wipe it.
                if held
                    .emptied_uncertain
                    .as_ref()
                    .is_some_and(|emptied| emptied.by == by)
                {
                    held.emptied_uncertain = None;
                }
                held.clear_mismatched_uncertain();
                if remote.is_some() {
                    held.remote = remote;
                }
            }
            told
        });
        self.changed();
    }

    /// The draft of the composer `key` names, which names no Remote, is written
    /// for the one whose key's fingerprint is `remote` now, and goes with that
    /// one: the Landing of the window `by` moved there with what was written on
    /// it. What another window wrote was written on that one's Landing, and
    /// stays as it is; what none has this run is each window's.
    pub fn written_for(&self, key: &str, remote: String, by: u64) {
        self.of(key).send_if_modified(|held| {
            if held.remote.is_some() && held.by.is_none_or(|wrote| wrote == by) {
                held.remote = Some(remote);
            }
            false
        });
        self.changed();
    }

    /// Gives `text`, which a send took from the composer `key` names, back
    /// to it, ahead of anything written there since, and tells Swift.
    pub fn give_back(&self, key: &str, text: &str) {
        self.of(key).send_modify(|held| {
            give(held, text, None);
            held.emptied_uncertain = None;
            held.clear_mismatched_uncertain();
        });
        self.changed();
    }

    /// Prepares an existing-Session prompt for delivery and durably persists
    /// its identity, content, delivery choice, and Remote/Session association
    /// to `drafts.json` before returning. If persistence fails or this future
    /// is cancelled mid-write, rolls back the unsent entry cleanly (and on
    /// write error returns `text` to the composer).
    pub async fn prepare_and_persist_prompt(
        &self,
        key: &str,
        remote: String,
        session_id: SessionId,
        text: &str,
        requested: RequestedDelivery,
    ) -> anyhow::Result<PreparedPrompt> {
        let prepared = self.begin_prompt_send(key, remote, session_id, text, requested);
        struct PreDeliveryRollback<'a> {
            drafts: &'a Drafts,
            key: &'a str,
            prepared: Option<PreparedPrompt>,
        }
        impl Drop for PreDeliveryRollback<'_> {
            fn drop(&mut self) {
                if let Some(prepared) = self.prepared.take() {
                    self.drafts.abort_unsent_prompt(self.key, prepared);
                }
            }
        }
        let mut rollback = PreDeliveryRollback {
            drafts: self,
            key,
            prepared: Some(prepared.clone()),
        };
        if let Err(error) = self.persist_now().await {
            drop(rollback);
            self.give_back(key, text);
            return Err(error);
        }
        rollback.prepared = None;
        Ok(prepared)
    }

    /// Prepares an existing-Session prompt for delivery: reuses the preserved
    /// uncertain [`PromptId`] (and original [`PromptDelivery`] for a sole Send
    /// action) if and only if `(remote, session_id, text, requested)` matches
    /// an unedited uncertain prompt for `key`; otherwise allocates a fresh
    /// [`PromptId`]. Keeps the pending send distinct from any later typing in
    /// the composer.
    fn begin_prompt_send(
        &self,
        key: &str,
        remote: String,
        session_id: SessionId,
        text: &str,
        requested: RequestedDelivery,
    ) -> PreparedPrompt {
        let sent = Sent(self.shared.sent.fetch_add(1, Ordering::Relaxed) + 1);
        let mut prepared = None;
        self.of(key).send_if_modified(|held| {
            let prior_maybe_sent = held.maybe_sent;
            let candidate = held
                .uncertain
                .take()
                .or_else(|| held.emptied_uncertain.take().map(|emptied| emptied.prompt));
            held.emptied_uncertain = None;
            let (id, delivery, was_uncertain, restored) = match candidate {
                Some(existing) if existing.matches(&remote, session_id, text, requested) => {
                    (existing.id, existing.delivery, true, Some(existing))
                }
                other => (PromptId::new(), requested.fallback(), false, other),
            };
            let prompt = UncertainPrompt {
                id,
                text: text.to_owned(),
                delivery,
                remote,
                session_id,
            };
            held.sending.push(OnItsWay {
                sent,
                text: text.to_owned(),
                remote: None,
                refused: false,
                prompt: Some(prompt.clone()),
            });
            held.maybe_sent = false;
            prepared = Some(PreparedPrompt {
                sent,
                prompt,
                was_uncertain,
                restored,
                prior_maybe_sent,
            });
            false
        });
        prepared.expect("send_if_modified always runs")
    }

    /// Reverts a [`PreparedPrompt`] whose persistence failed or was
    /// interrupted before any network delivery attempt started, restoring any
    /// prior uncertain prompt state cleanly.
    fn abort_unsent_prompt(&self, key: &str, prepared: PreparedPrompt) {
        self.of(key).send_if_modified(|held| {
            held.sending.retain(|on| on.sent != prepared.sent);
            held.maybe_sent |= prepared.prior_maybe_sent || prepared.was_uncertain;
            if held.uncertain.is_none() {
                held.uncertain = prepared
                    .restored
                    .filter(|u| held.text.trim().is_empty() || held.text.trim() == u.text);
            }
            false
        });
        self.changed();
    }

    /// Marks `text`, taken from the composer `key` names, as on its way to
    /// the Remote `remote` names by its key, where the composer's key names
    /// none: it is kept in that draft until [`Self::answered`] or
    /// [`Self::give_back_sent`] is told of it. What the composer holds is no
    /// longer said to have maybe been sent.
    pub fn sending(&self, key: &str, text: &str, remote: Option<String>) -> Sent {
        let sent = Sent(self.shared.sent.fetch_add(1, Ordering::Relaxed) + 1);
        self.of(key).send_if_modified(|held| {
            held.sending.push(OnItsWay {
                sent,
                text: text.to_owned(),
                remote,
                refused: false,
                prompt: None,
            });
            held.maybe_sent = false;
            false
        });
        self.changed();
        sent
    }

    /// Has the Prompt `sent` on its way from the composer `key` names asked
    /// for again, with `text` in its place where a Prompt is written
    /// instead: it may be sent once more.
    pub fn resending(&self, key: &str, sent: Sent, text: Option<&str>) {
        self.of(key).send_if_modified(|held| {
            if let Some(on) = held.sending.iter_mut().find(|on| on.sent == sent) {
                if let Some(text) = text {
                    text.clone_into(&mut on.text);
                }
                on.refused = false;
            }
            false
        });
        self.changed();
    }

    /// The Prompt `sent` on its way from the composer `key` names was
    /// refused, so it surely was not sent: it is kept in the draft, and a
    /// later run says nothing of its having maybe been sent. Written at once.
    pub fn refused(&self, key: &str, sent: Sent) {
        self.of(key).send_if_modified(|held| {
            if let Some(on) = held.sending.iter_mut().find(|on| on.sent == sent) {
                on.refused = true;
            }
            false
        });
        self.write_now();
    }

    /// The Prompt `sent` from the composer `key` names was answered: the
    /// draft keeps it no more, which is written at once.
    pub fn answered(&self, key: &str, sent: Sent) {
        let mut was = false;
        self.of(key).send_if_modified(|held| {
            let before = held.sending.len();
            held.sending.retain(|on| on.sent != sent);
            was = held.sending.len() != before;
            false
        });
        if was {
            self.write_now();
        }
    }

    /// Gives `text` back to the composer `key` names, as
    /// [`Self::give_back`] does, as what the Prompt `sent` on its way from it
    /// became: kept in its draft throughout, and said to have maybe been sent
    /// where it `maybe_sent`. Written at once. A composer whose key names no
    /// Remote is given nothing back that was sent to one released since: it is
    /// turned to another by now, and what was written for the one is no part of
    /// what is sent to the next.
    pub fn give_back_sent(&self, key: &str, sent: Sent, text: &str, maybe_sent: bool) {
        self.of(key).send_if_modified(|held| {
            let mut to = None;
            let mut prompt = None;
            match held.sending.iter().position(|on| on.sent == sent) {
                Some(at) => {
                    let on = held.sending.remove(at);
                    to.clone_from(&on.remote);
                    prompt = on.prompt;
                    held.remote = held.remote.take().or(on.remote);
                }
                None if names_no_remote(key) => return false,
                None => {}
            }
            give(held, text, to);
            held.maybe_sent |= maybe_sent;
            held.emptied_uncertain = None;
            if maybe_sent {
                if let Some(prompt) = prompt {
                    held.uncertain = (held.text.trim() == prompt.text).then_some(prompt);
                }
            } else {
                held.clear_mismatched_uncertain();
            }
            true
        });
        self.write_now();
    }

    /// Marks the Session `key` names as being begun: no listing drops its
    /// draft until one has held it.
    pub fn beginning(&self, key: &str) {
        self.shared
            .beginning
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .insert(key.to_owned());
    }

    /// The Session `key` names, being begun, was discarded unmade: its draft
    /// goes with it, as nothing opens it again.
    pub fn abandoned(&self, key: &str) {
        self.shared
            .beginning
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .remove(key);
        self.drop_where(|dropped, _, _| dropped == key);
    }

    /// Drops every draft written for a Remote other than those whose keys
    /// `held` holds, as a Remote removed drops its drafts, the Landing's
    /// among them where it was written for it; and keeps nothing for another
    /// from now on. Of a draft whose key names no Remote, what was on its way to
    /// one released, or was given back from there, goes whatever Remote the rest
    /// was written for.
    pub fn keep_remotes(&self, held: &[String]) {
        *self
            .shared
            .remotes
            .lock()
            .unwrap_or_else(|poison| poison.into_inner()) = Some(held.iter().cloned().collect());
        let mut dropped_any =
            self.drop_where(|_, remote, _| remote.is_some_and(|remote| !held.contains(&remote)));
        let released =
            |remote: &Option<String>| remote.as_ref().is_some_and(|remote| !held.contains(remote));
        for (key, draft) in self.lock().iter() {
            if names_no_remote(key) {
                draft.send_if_modified(|draft| {
                    let sending_before = draft.sending.len();
                    let given_before = draft.given.len();
                    draft.sending.retain(|on| !released(&on.remote));
                    draft.given.retain(|given| !released(&given.remote));
                    if draft.sending.len() != sending_before || draft.given.len() != given_before {
                        dropped_any = true;
                    }
                    false
                });
            }
        }
        if dropped_any {
            self.write_now();
        } else {
            self.changed();
        }
    }

    /// Drops the draft of every Session of the Remote `fingerprint` that its
    /// listing, asked for at `asked`, does not hold, where it is not written
    /// since and holds no Prompt on its way; a Session being begun only once
    /// a listing has held it.
    pub fn listed(&self, fingerprint: &str, holds: impl Fn(SessionId) -> bool, asked: Instant) {
        let of_this = |key: &str| {
            crate::listing::referenced(key)
                .filter(|(remote, _)| *remote == fingerprint)
                .map(|(_, session)| session)
        };
        let beginning = {
            let mut beginning = self
                .shared
                .beginning
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            beginning.retain(|key| !of_this(key).is_some_and(&holds));
            beginning.clone()
        };
        self.drop_where(|key, _, held| {
            of_this(key).is_some_and(|session| !holds(session))
                && !beginning.contains(key)
                && held.sending.is_empty()
                && held.touched.is_none_or(|touched| touched < asked)
        });
    }

    /// Drops every draft with anything in it that `drop` says to, by its key
    /// and the Remote it was written for, without a word to Swift. Answers
    /// whether any draft was dropped.
    fn drop_where(&self, drop: impl Fn(&str, Option<String>, &Held) -> bool) -> bool {
        let mut any = false;
        for (key, held) in self.lock().iter() {
            held.send_if_modified(|held| {
                let empty = held.text.is_empty()
                    && held.sending.is_empty()
                    && held.uncertain.is_none()
                    && held.emptied_uncertain.is_none();
                if !empty && drop(key, held.remote_for(key), held) {
                    held.dropped();
                    any = true;
                }
                false
            });
        }
        if any {
            self.changed();
        }
        any
    }
}

impl Held {
    /// The Remote the draft the composer `key` names is written for, by its
    /// key: the one its key names, or where it names none the one recorded.
    fn remote_for(&self, key: &str) -> Option<String> {
        crate::listing::referenced(key)
            .map(|(remote, _)| remote.to_owned())
            .or_else(|| self.uncertain.as_ref().map(|prompt| prompt.remote.clone()))
            .or_else(|| {
                self.sending.iter().rev().find_map(|on| {
                    on.prompt
                        .as_ref()
                        .map(|prompt| prompt.remote.clone())
                        .or_else(|| on.remote.clone())
                })
            })
            .or_else(|| self.remote.clone())
    }
}

impl Shared {
    /// What the file is to keep: every draft with anything in it, written
    /// for a Remote still held or for none.
    fn kept(&self) -> BTreeMap<String, KeptDraft> {
        let remotes = self
            .remotes
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .clone();
        self.held
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .iter()
            .filter_map(|(key, held)| {
                let held = held.borrow();
                let held_for = held.remote_for(key).is_none_or(|remote| {
                    remotes
                        .as_ref()
                        .is_none_or(|remotes| remotes.contains(&remote))
                });
                let kept = held.kept();
                (held_for && !kept.is_empty()).then(|| (key.clone(), kept))
            })
            .collect()
    }

    /// Writes every draft to the file, whole or not at all, or removes it
    /// where none has anything in it, returning any I/O failure.
    fn write_checked(&self) -> anyhow::Result<()> {
        let Some(kept) = &self.kept else {
            return Ok(());
        };
        let _writing = kept
            .writing
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let drafts = self.kept();
        if drafts.is_empty() {
            match std::fs::remove_file(&kept.path) {
                Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error.into()),
                _ => Ok(()),
            }
        } else {
            shaman_pairing::write_private_json(&kept.path, &drafts)
        }
    }

    /// Writes every draft to the file, whole or not at all, or removes it
    /// where none has anything in it.
    fn write(&self) {
        if let Err(error) = self.write_checked() {
            tracing::warn!("the drafts were not kept: {error:#}");
        }
    }
}

/// Writes the drafts each time `after` passes without a change once one is
/// told of, for as long as the core runs.
async fn write_behind(shared: Arc<Shared>, after: Duration) {
    let Some(kept) = &shared.kept else {
        return;
    };
    loop {
        kept.changed.notified().await;
        // A moment after the last change: each one more waits afresh.
        loop {
            tokio::select! {
                () = kept.changed.notified() => {}
                () = tokio::time::sleep(after) => break,
            }
        }
        let writing = shared.clone();
        if let Err(error) = tokio::task::spawn_blocking(move || writing.write()).await {
            tracing::warn!("the drafts were not kept: {error}");
        }
    }
}

/// Puts `text` back in `held`, ahead of what is written, as a new version
/// Swift is to hear of.
fn give(held: &mut Held, text: &str, remote: Option<String>) {
    held.version += 1;
    held.given.push(Given {
        version: held.version,
        text: text.to_owned(),
        remote,
    });
    if held.given.len() > GIVEN_TOLD {
        held.given.remove(0);
    }
    held.text = ahead(text, &held.text);
    held.touched = Some(Instant::now());
}

/// `given` ahead of `written`, which nothing but blanks counts as nothing.
fn ahead(given: &str, written: &str) -> String {
    if written.trim().is_empty() {
        given.to_owned()
    } else {
        format!("{given}\n{written}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_draft_is_what_was_last_handed_in_and_empty_where_none_was() {
        let drafts = Drafts::default();
        assert_eq!(drafts.get("desk/1"), Draft::default());
        drafts.set("desk/1", "half a thought".to_owned(), 0);
        drafts.set("desk/2", "another".to_owned(), 0);
        assert_eq!(drafts.get("desk/1").text, "half a thought");
        drafts.set("desk/1", String::new(), 0);
        assert_eq!(drafts.get("desk/1").text, "");
        assert_eq!(drafts.get("desk/2").text, "another");
    }

    #[test]
    fn each_window_is_told_whether_it_wrote_the_draft_last_and_what_was_given_back_since() {
        let drafts = Drafts::default();
        let (first, second) = (Some(1), Some(2));
        drafts.set_for("desk/1", "Tidy the build".to_owned(), 0, None, first);
        drafts.set_for("desk/1", "Map the docs".to_owned(), 0, None, second);
        assert_eq!(drafts.get_for("desk/1", first).text, "Map the docs");
        assert!(
            !drafts.get_for("desk/1", first).written_here,
            "the other wrote it last"
        );
        assert!(drafts.get_for("desk/1", second).written_here);

        drafts.give_back("desk/1", "One more thing");
        let told = drafts.get_for("desk/1", first);
        assert_eq!(told.version, 1);
        assert_eq!(
            told.given,
            [GivenBack {
                version: 1,
                text: "One more thing".to_owned()
            }]
        );
        // One window taking it in and writing over it leaves it told to the
        // other, which may not have heard of it yet.
        drafts.set_for(
            "desk/1",
            "One more thing\nMap the docs".to_owned(),
            1,
            None,
            second,
        );
        assert_eq!(drafts.get_for("desk/1", first).given.len(), 1);
        drafts.set_for("desk/1", "Tidy the build".to_owned(), 0, None, first);
        assert_eq!(
            drafts.get_for("desk/1", first).text,
            "One more thing\nTidy the build",
            "written over a version older than what was given back, it stands ahead"
        );
    }

    #[test]
    fn what_is_told_of_given_back_text_is_its_latest_few() {
        let drafts = Drafts::default();
        for given in 0..40 {
            drafts.give_back("desk/1", &format!("prompt {given}"));
        }
        let told = drafts.get("desk/1");
        assert_eq!(told.version, 40);
        assert_eq!(told.given.len(), GIVEN_TOLD);
        assert_eq!(told.given.last().map(|given| given.version), Some(40));
    }

    #[test]
    fn text_given_back_stands_ahead_of_anything_written_since() {
        let drafts = Drafts::default();
        drafts.give_back("desk/1", "Tidy the build");
        assert_eq!(
            drafts.get("desk/1"),
            Draft {
                text: "Tidy the build".to_owned(),
                version: 1,
                given: vec![GivenBack {
                    version: 1,
                    text: "Tidy the build".to_owned(),
                },],
                written_here: true,
            }
        );

        drafts.set("desk/2", "and then".to_owned(), 0);
        drafts.give_back("desk/2", "Tidy the build");
        assert_eq!(drafts.get("desk/2").text, "Tidy the build\nand then");

        drafts.set("desk/3", "  ".to_owned(), 0);
        drafts.give_back("desk/3", "Tidy the build");
        assert_eq!(
            drafts.get("desk/3").text,
            "Tidy the build",
            "nothing but blanks is nothing written"
        );
    }

    #[test]
    fn keystrokes_written_over_a_version_before_a_give_back_keep_what_was_given_back_ahead() {
        let drafts = Drafts::default();
        drafts.set("desk/1", "and then".to_owned(), 0);
        drafts.give_back("desk/1", "Tidy the build");
        drafts.give_back("desk/1", "Steer it");

        // Swift has heard of neither, and goes on typing.
        drafts.set("desk/1", "and then t".to_owned(), 0);
        assert_eq!(
            drafts.get("desk/1").text,
            "Steer it\nTidy the build\nand then t"
        );
        drafts.set("desk/1", "and then th".to_owned(), 0);
        assert_eq!(
            drafts.get("desk/1").text,
            "Steer it\nTidy the build\nand then th",
            "given back once however often it is written over"
        );
        // It has heard of the first alone.
        drafts.set("desk/1", "Tidy the build\nand then th".to_owned(), 1);
        assert_eq!(
            drafts.get("desk/1").text,
            "Steer it\nTidy the build\nand then th"
        );

        // Caught up, its change is taken as it stands.
        let caught_up = drafts.get("desk/1");
        assert_eq!(caught_up.version, 2);
        drafts.set("desk/1", "Steer it".to_owned(), 2);
        assert_eq!(drafts.get("desk/1").text, "Steer it");
        drafts.set("desk/1", "Steer it now".to_owned(), 0);
        assert_eq!(
            drafts.get("desk/1").text,
            "Steer it now",
            "nothing given back is owed once Swift caught up"
        );
    }

    #[tokio::test]
    async fn swift_is_told_only_of_what_the_core_changes_on_its_own() {
        let drafts = Drafts::default();
        let mut changes = drafts.changes("desk/1");
        assert_eq!(changes.borrow_and_update().draft_for(None).text, "");

        drafts.set("desk/1", "typed".to_owned(), 0);
        tokio::task::yield_now().await;
        assert!(
            !changes.has_changed().unwrap(),
            "Swift holds its own change"
        );

        drafts.give_back("desk/1", "Tidy the build");
        changes.changed().await.unwrap();
        assert_eq!(
            changes.borrow_and_update().draft_for(None),
            Draft {
                text: "Tidy the build\ntyped".to_owned(),
                version: 1,
                given: vec![GivenBack {
                    version: 1,
                    text: "Tidy the build".to_owned(),
                },],
                written_here: true,
            }
        );

        drafts.set("desk/1", "typed!".to_owned(), 0);
        changes.changed().await.unwrap();
        assert_eq!(
            changes.borrow_and_update().draft_for(None).text,
            "Tidy the build\ntyped!",
            "a change over an older version is told back with what was given"
        );
    }

    /// A Session's key on the Remote `fingerprint`, as Swift hands it in.
    fn key(fingerprint: &str, session: SessionId) -> String {
        format!("{fingerprint}/{session}")
    }

    /// What the file in `directory` keeps, by key.
    fn on_disk(directory: &Path) -> BTreeMap<String, String> {
        kept_in(directory)
            .into_iter()
            .map(|(key, kept)| (key, kept.text))
            .collect()
    }

    /// Every draft the file in `directory` keeps, whole.
    fn kept_in(directory: &Path) -> BTreeMap<String, KeptDraft> {
        shaman_pairing::read_records(&directory.join(DRAFTS_FILE)).unwrap()
    }

    /// The text the file in `directory` keeps under `key`.
    fn text(directory: &Path, key: &str) -> Option<String> {
        on_disk(directory).remove(key)
    }

    /// What the file in `directory` keeps once it keeps what `kept` looks
    /// for, as it is written a moment after the last change.
    async fn on_disk_until(
        directory: &Path,
        kept: impl Fn(&BTreeMap<String, String>) -> bool,
    ) -> BTreeMap<String, String> {
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if let Ok(drafts) = shaman_pairing::read_records::<BTreeMap<String, KeptDraft>>(
                    &directory.join(DRAFTS_FILE),
                ) {
                    let drafts = drafts
                        .into_iter()
                        .map(|(key, kept)| (key, kept.text))
                        .collect();
                    if kept(&drafts) {
                        return drafts;
                    }
                }
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
        })
        .await
        .expect("the drafts were kept in time")
    }

    /// A moment far longer than any test waits.
    const NEVER: Duration = Duration::from_secs(3_600);

    #[tokio::test(flavor = "multi_thread")]
    async fn drafts_are_written_a_moment_after_the_last_change_as_text_alone() {
        let directory = tempfile::tempdir().unwrap();
        let drafts = Drafts::open(
            directory.path(),
            Duration::from_millis(30),
            &tokio::runtime::Handle::current(),
        );
        let session = key("desk", SessionId::new());
        drafts.set(&session, "half".to_owned(), 0);
        drafts.set(&session, "half a thought".to_owned(), 0);
        drafts.set(beginning_key(), "a new one".to_owned(), 0);
        assert!(!directory.path().join(DRAFTS_FILE).exists(), "not at once");

        let kept = on_disk_until(directory.path(), |kept| !kept.is_empty()).await;
        assert_eq!(
            kept,
            BTreeMap::from([
                (session.clone(), "half a thought".to_owned()),
                (beginning_key().to_owned(), "a new one".to_owned()),
            ])
        );
        let reopened = Drafts::open(directory.path(), NEVER, &tokio::runtime::Handle::current());
        assert_eq!(
            reopened.get(&session),
            Draft {
                text: "half a thought".to_owned(),
                version: 0,
                given: Vec::new(),
                written_here: true,
            }
        );

        drafts.set(&session, " ".to_owned(), 0);
        drafts.set(beginning_key(), String::new(), 0);
        tokio::time::timeout(Duration::from_secs(5), async {
            while directory.path().join(DRAFTS_FILE).exists() {
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
        })
        .await
        .expect("a file of nothing goes");
    }

    /// Lets the write a moment after the last change run, on a runtime whose
    /// clock stands still but as a test moves it, and waits for its file.
    async fn written_by_now(directory: &Path) -> BTreeMap<String, KeptDraft> {
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            if let Ok(kept) = shaman_pairing::read_records::<BTreeMap<String, KeptDraft>>(
                &directory.join(DRAFTS_FILE),
            ) && !kept.is_empty()
            {
                return kept;
            }
            assert!(std::time::Instant::now() < deadline, "never written");
            // The write runs on the blocking pool; the task that waits on it,
            // here.
            std::thread::sleep(Duration::from_millis(1));
            tokio::task::yield_now().await;
        }
    }

    #[tokio::test(start_paused = true)]
    async fn typing_on_puts_the_write_off_and_writing_now_writes_at_once() {
        let directory = tempfile::tempdir().unwrap();
        let after = Duration::from_millis(500);
        let drafts = Drafts::open(directory.path(), after, &tokio::runtime::Handle::current());
        let session = key("desk", SessionId::new());
        for typed in ["T", "Ti", "Tid", "Tidy", "Tidy "] {
            drafts.set(&session, typed.to_owned(), 0);
            tokio::time::sleep(after - Duration::from_millis(1)).await;
        }
        assert!(
            !directory.path().join(DRAFTS_FILE).exists(),
            "nothing is written while typing goes on"
        );
        tokio::time::sleep(Duration::from_millis(2)).await;
        let kept = written_by_now(directory.path()).await;
        assert_eq!(
            kept.get(&session).map(|kept| kept.text.as_str()),
            Some("Tidy ")
        );

        let drafts = Drafts::open(directory.path(), NEVER, &tokio::runtime::Handle::current());
        drafts.set(&session, "Tidy the build".to_owned(), 0);
        drafts.write_now();
        assert_eq!(
            text(directory.path(), &session).as_deref(),
            Some("Tidy the build")
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_prompt_on_its_way_is_kept_in_its_draft_until_it_is_answered() {
        let directory = tempfile::tempdir().unwrap();
        let drafts = Drafts::open(directory.path(), NEVER, &tokio::runtime::Handle::current());
        let session = key("desk", SessionId::new());
        drafts.set(&session, "Tidy the build".to_owned(), 0);
        // The field empties as it sends, and is written in again.
        drafts.set(&session, String::new(), 0);
        let sent = drafts.sending(&session, "Tidy the build", None);
        drafts.set(&session, "and the docs".to_owned(), 0);
        assert_eq!(drafts.get(&session).text, "and the docs", "Swift's own");
        drafts.write_now();
        assert_eq!(
            on_disk(directory.path()).get(&session).map(String::as_str),
            Some("Tidy the build\nand the docs"),
            "kept ahead of what is written, should the app end before it is answered"
        );

        drafts.answered(&session, sent);
        drafts.write_now();
        assert_eq!(
            on_disk(directory.path()).get(&session).map(String::as_str),
            Some("and the docs")
        );
        drafts.set(&session, String::new(), 0);
        drafts.write_now();
        assert_eq!(on_disk(directory.path()), BTreeMap::new());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_prompt_on_its_way_given_back_is_kept_once() {
        let directory = tempfile::tempdir().unwrap();
        let drafts = Drafts::open(directory.path(), NEVER, &tokio::runtime::Handle::current());
        let landing = beginning_key();
        let sent = drafts.sending(landing, "Tidy the build", None);
        drafts.resending(landing, sent, Some("Tidy the whole build"));
        drafts.write_now();
        assert_eq!(
            on_disk(directory.path()).get(landing).map(String::as_str),
            Some("Tidy the whole build"),
            "a Prompt written instead takes its place"
        );

        drafts.give_back_sent(landing, sent, "Tidy the whole build", false);
        assert_eq!(
            drafts.get(landing),
            Draft {
                text: "Tidy the whole build".to_owned(),
                version: 1,
                given: vec![GivenBack {
                    version: 1,
                    text: "Tidy the whole build".to_owned(),
                },],
                written_here: true,
            }
        );
        drafts.write_now();
        assert_eq!(
            on_disk(directory.path()).get(landing).map(String::as_str),
            Some("Tidy the whole build")
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_remote_no_longer_held_drops_its_drafts_and_no_others() {
        let directory = tempfile::tempdir().unwrap();
        let drafts = Drafts::open(directory.path(), NEVER, &tokio::runtime::Handle::current());
        let (desk, lab) = (key("desk", SessionId::new()), key("lab", SessionId::new()));
        drafts.set(&desk, "on the desk".to_owned(), 0);
        drafts.set(&lab, "in the lab".to_owned(), 0);
        drafts.sending(&lab, "on its way to the lab", None);
        drafts.set(beginning_key(), "a new one".to_owned(), 0);
        let mut told = drafts.changes(&lab);
        told.borrow_and_update();

        drafts.keep_remotes(&["desk".to_owned()]);
        assert_eq!(drafts.get(&lab).text, "");
        assert!(
            !told.has_changed().unwrap(),
            "nothing is pushed into a field"
        );
        drafts.write_now();
        assert_eq!(
            on_disk(directory.path()),
            BTreeMap::from([
                (desk, "on the desk".to_owned()),
                (beginning_key().to_owned(), "a new one".to_owned()),
            ])
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_session_absent_from_a_listing_asked_after_its_draft_was_written_drops_it() {
        let directory = tempfile::tempdir().unwrap();
        let (gone, listed, sending, typed_since, elsewhere) = (
            SessionId::new(),
            SessionId::new(),
            SessionId::new(),
            SessionId::new(),
            SessionId::new(),
        );
        let drafts = Drafts::open(directory.path(), NEVER, &tokio::runtime::Handle::current());
        for session in [gone, listed, sending, typed_since] {
            drafts.set(&key("desk", session), "written".to_owned(), 0);
        }
        drafts.set(&key("lab", elsewhere), "written".to_owned(), 0);
        drafts.write_now();
        // The next run, before any listing is asked.
        let drafts = Drafts::open(directory.path(), NEVER, &tokio::runtime::Handle::current());
        drafts.sending(&key("desk", sending), "on its way", None);
        let asked = Instant::now();
        drafts.set(&key("desk", typed_since), "written since".to_owned(), 0);
        let mut told = drafts.changes(&key("desk", gone));
        told.borrow_and_update();

        drafts.listed("desk", |session| session == listed, asked);
        assert_eq!(drafts.get(&key("desk", gone)).text, "");
        assert!(
            !told.has_changed().unwrap(),
            "nothing is pushed into a field"
        );
        for (kept, why) in [
            (key("desk", listed), "listed"),
            (
                key("desk", sending),
                "a Prompt on its way is kept until answered",
            ),
            (
                key("desk", typed_since),
                "written since the listing was asked",
            ),
            (key("lab", elsewhere), "of another Remote"),
        ] {
            assert_ne!(drafts.get(&kept).text, "", "{why}");
        }
        drafts.write_now();
        assert!(!on_disk(directory.path()).contains_key(&key("desk", gone)));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_prompt_given_back_is_still_told_of_once_its_draft_is_dropped() {
        let directory = tempfile::tempdir().unwrap();
        let drafts = Drafts::open(directory.path(), NEVER, &tokio::runtime::Handle::current());
        let gone = key("desk", SessionId::new());
        let sent = drafts.sending(&gone, "One more thing", None);
        drafts.set(&gone, "written meanwhile".to_owned(), 0);
        let mut told = drafts.changes(&gone);
        told.borrow_and_update();

        // The send fails as its Session goes, and the listing without it
        // lands before the field has heard.
        drafts.give_back_sent(&gone, sent, "One more thing", false);
        drafts.listed("desk", |_| false, Instant::now());
        told.changed().await.unwrap();
        let heard = told.borrow_and_update().draft_for(None);
        assert_eq!(heard.text, "", "the draft is dropped");
        assert_eq!(
            heard.given,
            [GivenBack {
                version: 1,
                text: "One more thing".to_owned()
            }],
            "and the field is told of the Prompt it gave up to the send"
        );
        drafts.write_now();
        assert!(
            !on_disk(directory.path()).contains_key(&gone),
            "nothing of it is kept"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_file_that_cannot_be_read_keeps_nothing_and_is_written_over() {
        let directory = tempfile::tempdir().unwrap();
        std::fs::write(directory.path().join(DRAFTS_FILE), b"{ not json").unwrap();
        let drafts = Drafts::open(directory.path(), NEVER, &tokio::runtime::Handle::current());
        assert_eq!(drafts.get(beginning_key()), Draft::default());
        drafts.set(beginning_key(), "a new one".to_owned(), 0);
        drafts.write_now();
        assert_eq!(
            on_disk(directory.path())
                .get(beginning_key())
                .map(String::as_str),
            Some("a new one")
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn an_answer_is_written_at_once() {
        let directory = tempfile::tempdir().unwrap();
        let drafts = Drafts::open(directory.path(), NEVER, &tokio::runtime::Handle::current());
        let session = key("desk", SessionId::new());
        let sent = drafts.sending(&session, "Tidy the build", None);
        drafts.write_now();
        assert_eq!(
            text(directory.path(), &session).as_deref(),
            Some("Tidy the build")
        );

        drafts.answered(&session, sent);
        assert_eq!(
            text(directory.path(), &session),
            None,
            "with no moment waited and nothing else asked"
        );

        let sent = drafts.sending(&session, "Steer it", None);
        drafts.write_now();
        drafts.give_back_sent(&session, sent, "Steer it", false);
        drafts.set(&session, "Steer it now".to_owned(), 1);
        assert_eq!(
            kept_in(directory.path()).get(&session),
            Some(&KeptDraft {
                text: "Steer it".to_owned(),
                ..KeptDraft::default()
            }),
            "given back, at once, and no longer on its way"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_prompt_refused_on_its_way_is_kept_as_surely_unsent_until_it_is_asked_for_again() {
        let directory = tempfile::tempdir().unwrap();
        let drafts = Drafts::open(directory.path(), NEVER, &tokio::runtime::Handle::current());
        let landing = beginning_key();
        let sent = drafts.sending(landing, "Tidy the build", None);
        drafts.refused(landing, sent);
        assert_eq!(
            kept_in(directory.path()).get(landing),
            Some(&KeptDraft {
                text: "Tidy the build".to_owned(),
                ..KeptDraft::default()
            }),
            "kept at once, and not as maybe sent"
        );

        drafts.resending(landing, sent, None);
        drafts.write_now();
        assert!(
            kept_in(directory.path())
                .get(landing)
                .is_some_and(|kept| kept.maybe_sent),
            "on its way again"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn what_may_have_been_sent_says_so_the_next_run_until_it_is_sent_or_emptied() {
        let directory = tempfile::tempdir().unwrap();
        let drafts = Drafts::open(directory.path(), NEVER, &tokio::runtime::Handle::current());
        let (lost, ended) = (key("desk", SessionId::new()), key("desk", SessionId::new()));
        let sent = drafts.sending(&lost, "Tidy the build", None);
        drafts.give_back_sent(&lost, sent, "Tidy the build", true);
        assert!(drafts.maybe_sent(&lost));
        // The app is ended with this one on its way.
        drafts.sending(&ended, "Steer it", None);
        drafts.write_now();

        let drafts = Drafts::open(directory.path(), NEVER, &tokio::runtime::Handle::current());
        for (key, text) in [(&lost, "Tidy the build"), (&ended, "Steer it")] {
            assert_eq!(drafts.get(key).text, text);
            assert!(drafts.maybe_sent(key), "{text} may have been sent");
        }

        drafts.set(&lost, "Tidy the build again".to_owned(), 0);
        assert!(drafts.maybe_sent(&lost), "still the text it belongs to");
        drafts.sending(&lost, "Tidy the build again", None);
        assert!(!drafts.maybe_sent(&lost), "sent again");
        drafts.set(&ended, String::new(), 0);
        assert!(!drafts.maybe_sent(&ended), "emptied");
        drafts.write_now();
        assert!(
            kept_in(directory.path())
                .values()
                .all(|kept| !kept.maybe_sent || !kept.text.is_empty()),
        );
        assert_eq!(text(directory.path(), &ended), None);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_session_being_begun_keeps_its_draft_until_a_listing_has_held_it() {
        let directory = tempfile::tempdir().unwrap();
        let drafts = Drafts::open(directory.path(), NEVER, &tokio::runtime::Handle::current());
        let (begun, discarded) = (SessionId::new(), SessionId::new());
        for session in [begun, discarded] {
            drafts.beginning(&key("desk", session));
            drafts.set(&key("desk", session), "written as it begins".to_owned(), 0);
        }

        drafts.listed("desk", |_| false, Instant::now());
        assert_eq!(
            drafts.get(&key("desk", begun)).text,
            "written as it begins",
            "no listing held it yet"
        );
        drafts.listed("desk", |session| session == begun, Instant::now());
        drafts.listed("desk", |_| false, Instant::now());
        assert_eq!(
            drafts.get(&key("desk", begun)).text,
            "",
            "once a listing has held it, one that does not drops it"
        );

        assert_eq!(
            drafts.get(&key("desk", discarded)).text,
            "written as it begins"
        );
        drafts.abandoned(&key("desk", discarded));
        assert_eq!(drafts.get(&key("desk", discarded)).text, "");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn the_landings_draft_goes_with_the_remote_it_was_written_for_and_not_as_the_landing_moves()
     {
        let directory = tempfile::tempdir().unwrap();
        let drafts = Drafts::open(directory.path(), NEVER, &tokio::runtime::Handle::current());
        let landing = beginning_key();
        drafts.keep_remotes(&["desk".to_owned(), "lab".to_owned()]);
        drafts.set_for(
            landing,
            "for the lab".to_owned(),
            0,
            Some("lab".to_owned()),
            None,
        );
        // The Landing moves to the desk, and nothing more is written.
        drafts.keep_remotes(&["desk".to_owned(), "lab".to_owned()]);
        drafts.write_now();
        assert_eq!(
            kept_in(directory.path()).get(landing),
            Some(&KeptDraft {
                text: "for the lab".to_owned(),
                remote: Some("lab".to_owned()),
                ..KeptDraft::default()
            })
        );

        let drafts = Drafts::open(directory.path(), NEVER, &tokio::runtime::Handle::current());
        drafts.keep_remotes(&["desk".to_owned()]);
        assert_eq!(drafts.get(landing).text, "", "the lab is no longer held");

        drafts.set_for(
            landing,
            "for the desk".to_owned(),
            0,
            Some("desk".to_owned()),
            None,
        );
        drafts.keep_remotes(&["desk".to_owned()]);
        assert_eq!(drafts.get(landing).text, "for the desk");
        drafts.set(landing, String::new(), 0);
        drafts.set(landing, "for no remote yet".to_owned(), 0);
        drafts.keep_remotes(&[]);
        assert_eq!(
            drafts.get(landing).text,
            "for no remote yet",
            "emptied, it was written for none"
        );

        // A Prompt sent from it, given back, is written for where it went.
        let sent = drafts.sending(landing, "Begin it", Some("desk".to_owned()));
        drafts.set(landing, String::new(), 0);
        drafts.give_back_sent(landing, sent, "Begin it", false);
        drafts.keep_remotes(&["lab".to_owned()]);
        assert_eq!(drafts.get(landing).text, "");
    }

    #[test]
    fn one_windows_landing_moving_leaves_what_another_wrote_where_it_was_written() {
        let drafts = Drafts::default();
        let landing = beginning_key();
        let wrote = |text: &str, remote: &str, by: u64| {
            drafts.set_for(
                landing,
                text.to_owned(),
                0,
                Some(remote.to_owned()),
                Some(by),
            );
        };
        wrote("Tidy the desk", "desk", 1);
        drafts.written_for(landing, "lab".to_owned(), 2);
        drafts.keep_remotes(&["desk".to_owned()]);
        assert_eq!(drafts.get(landing).text, "Tidy the desk");

        // Its own window's move takes it along.
        drafts.written_for(landing, "attic".to_owned(), 1);
        drafts.keep_remotes(&["attic".to_owned()]);
        assert_eq!(drafts.get(landing).text, "Tidy the desk");
        drafts.keep_remotes(&["desk".to_owned()]);
        assert_eq!(drafts.get(landing).text, "");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn nothing_is_kept_for_a_remote_no_longer_held_however_late_it_comes() {
        let directory = tempfile::tempdir().unwrap();
        let drafts = Drafts::open(directory.path(), NEVER, &tokio::runtime::Handle::current());
        let (desk, lab) = (key("desk", SessionId::new()), key("lab", SessionId::new()));
        let sent = drafts.sending(&lab, "Tidy the lab", None);
        drafts.keep_remotes(&["desk".to_owned()]);
        drafts.set(&desk, "on the desk".to_owned(), 0);

        // The send to the lab ends after the lab went.
        drafts.give_back_sent(&lab, sent, "Tidy the lab", true);
        drafts.set(&lab, "and more".to_owned(), 1);
        drafts.write_now();
        assert_eq!(
            on_disk(directory.path()),
            BTreeMap::from([(desk, "on the desk".to_owned())])
        );
    }

    /// The Landing is written for wherever it stands, so a Prompt sent
    /// from there to a Remote released since never comes to stand ahead of what
    /// is written for another, whichever of the two its answer or the release
    /// comes first.
    #[test]
    fn a_prompt_sent_to_a_remote_released_is_never_put_ahead_of_one_written_for_another() {
        for answered_first in [false, true] {
            let drafts = Drafts::default();
            let landing = beginning_key();
            let sent = drafts.sending(landing, "Wipe the lab", Some("lab".to_owned()));
            drafts.set_for(
                landing,
                "Tidy".to_owned(),
                0,
                Some("desk".to_owned()),
                Some(1),
            );
            if answered_first {
                // Both are still held, so the field is told of it, and has yet to
                // hear as the lab goes.
                drafts.give_back_sent(landing, sent, "Wipe the lab", false);
                drafts.set_for(landing, String::new(), 1, Some("desk".to_owned()), Some(1));
            }
            drafts.keep_remotes(&["desk".to_owned()]);
            if !answered_first {
                drafts.give_back_sent(landing, sent, "Wipe the lab", true);
                assert!(!drafts.maybe_sent(landing));
            }
            // Another window, which never heard of it, writes over the version it
            // last knew.
            drafts.set_for(
                landing,
                "Tidy the desk".to_owned(),
                0,
                Some("desk".to_owned()),
                Some(2),
            );
            let told = drafts.get_for(landing, Some(2));
            assert_eq!(told.text, "Tidy the desk", "{answered_first}");
            assert!(told.given.is_empty(), "{told:?}");
        }
    }

    #[test]
    fn a_prompt_sent_to_a_remote_still_held_is_given_back_wherever_the_landing_stands() {
        let drafts = Drafts::default();
        let landing = beginning_key();
        let sent = drafts.sending(landing, "Tidy the lab", Some("lab".to_owned()));
        drafts.set_for(
            landing,
            "and more".to_owned(),
            0,
            Some("desk".to_owned()),
            None,
        );
        drafts.keep_remotes(&["desk".to_owned(), "lab".to_owned()]);
        drafts.give_back_sent(landing, sent, "Tidy the lab", false);
        assert_eq!(drafts.get(landing).text, "Tidy the lab\nand more");
    }

    fn beginning_key() -> &'static str {
        crate::beginning::LANDING_DRAFT
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn pending_session_prompt_stays_distinct_from_later_typing_and_reloads_cleanly() {
        let directory = tempfile::tempdir().unwrap();
        let drafts = Drafts::open(directory.path(), NEVER, &tokio::runtime::Handle::current());
        let session_id = SessionId::new();
        let session = key("desk", session_id);

        // Prompt in flight with empty composer -> persisted distinctly in `pending`.
        let prepared = drafts.begin_prompt_send(
            &session,
            "desk".to_owned(),
            session_id,
            "Tidy the build",
            RequestedDelivery::Explicit(PromptDelivery::Steer),
        );
        drafts.persist_now().await.unwrap();
        // User starts typing a newer draft while the send is still in flight.
        drafts.set(&session, "and the docs".to_owned(), 0);
        drafts.write_now();

        let disk = kept_in(directory.path());
        let entry = disk.get(&session).expect("kept on disk");
        assert_eq!(entry.text, "and the docs", "later typing stays distinct");
        assert_eq!(entry.pending, vec![prepared.prompt.clone()]);
        assert_eq!(entry.uncertain, None);
        assert!(entry.maybe_sent);

        // If the app ends while both exist, relaunch preserves both texts
        // without claiming the old ID for the combined text.
        let reopened = Drafts::open(directory.path(), NEVER, &tokio::runtime::Handle::current());
        assert_eq!(reopened.get(&session).text, "Tidy the build\nand the docs");
        assert!(reopened.maybe_sent(&session));
        let retry = reopened.begin_prompt_send(
            &session,
            "desk".to_owned(),
            session_id,
            "Tidy the build\nand the docs",
            RequestedDelivery::Explicit(PromptDelivery::Steer),
        );
        assert_ne!(
            retry.prompt.id, prepared.prompt.id,
            "combined text with later typing must not reuse the pending prompt ID"
        );

        // Back in the live run, once the pending send is answered, later
        // typing stays intact as an ordinary unsent draft.
        drafts.answered(&session, prepared.sent);
        assert_eq!(drafts.get(&session).text, "and the docs");
        assert!(!drafts.maybe_sent(&session));
        let disk = kept_in(directory.path());
        assert_eq!(
            disk.get(&session),
            Some(&KeptDraft {
                text: "and the docs".to_owned(),
                ..KeptDraft::default()
            })
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn pending_prompt_with_no_later_typing_survives_process_kill_and_reuses_id_on_unchanged_retry()
     {
        let directory = tempfile::tempdir().unwrap();
        let drafts = Drafts::open(directory.path(), NEVER, &tokio::runtime::Handle::current());
        let session_id = SessionId::new();
        let session = key("desk", session_id);

        let prepared = drafts.begin_prompt_send(
            &session,
            "desk".to_owned(),
            session_id,
            "Ship the fix",
            RequestedDelivery::Explicit(PromptDelivery::Queue),
        );
        drafts.persist_now().await.unwrap();

        // Simulate abrupt termination while in flight (never answered/given back).
        let reopened = Drafts::open(directory.path(), NEVER, &tokio::runtime::Handle::current());
        assert_eq!(reopened.get(&session).text, "Ship the fix");
        assert!(reopened.maybe_sent(&session));

        // Explicit unchanged retry (Swift empties field then calls send/queue).
        reopened.set(&session, String::new(), 0);
        let retry = reopened.begin_prompt_send(
            &session,
            "desk".to_owned(),
            session_id,
            "Ship the fix",
            RequestedDelivery::Explicit(PromptDelivery::Queue),
        );
        assert!(retry.was_uncertain);
        assert_eq!(retry.prompt, prepared.prompt);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn legacy_draft_and_corrupt_metadata_preserve_text_without_claiming_old_id() {
        let directory = tempfile::tempdir().unwrap();
        let legacy_sid = SessionId::new();
        let legacy_key = key("desk", legacy_sid);
        let mismatched_sid = SessionId::new();
        let mismatched_key = key("desk", mismatched_sid);
        let unknown_delivery_sid = SessionId::new();
        let unknown_delivery_key = key("desk", unknown_delivery_sid);

        let fake_old_id = PromptId::new();
        let raw = serde_json::json!({
            &legacy_key: {
                "text": "Legacy uncertain prompt",
                "maybe_sent": true
            },
            &mismatched_key: {
                "text": "Wrong session association",
                "maybe_sent": true,
                "uncertain": {
                    "id": fake_old_id,
                    "text": "Wrong session association",
                    "delivery": "steer",
                    "remote": "other-remote",
                    "session_id": legacy_sid
                }
            },
            &unknown_delivery_key: {
                "text": "Future delivery mode",
                "maybe_sent": true,
                "uncertain": {
                    "id": fake_old_id,
                    "text": "Future delivery mode",
                    "delivery": "priority_express",
                    "remote": "desk",
                    "session_id": unknown_delivery_sid
                }
            }
        });
        std::fs::write(
            directory.path().join(DRAFTS_FILE),
            serde_json::to_vec(&raw).unwrap(),
        )
        .unwrap();

        let drafts = Drafts::open(directory.path(), NEVER, &tokio::runtime::Handle::current());
        for (draft_key, sid, expected_text) in [
            (&legacy_key, legacy_sid, "Legacy uncertain prompt"),
            (&mismatched_key, mismatched_sid, "Wrong session association"),
            (
                &unknown_delivery_key,
                unknown_delivery_sid,
                "Future delivery mode",
            ),
        ] {
            assert_eq!(drafts.get(draft_key).text, expected_text);
            assert!(drafts.maybe_sent(draft_key));
            drafts.set(draft_key, String::new(), 0);
            let next = drafts.begin_prompt_send(
                draft_key,
                "desk".to_owned(),
                sid,
                expected_text,
                RequestedDelivery::Default(PromptDelivery::Steer),
            );
            assert!(
                !next.was_uncertain,
                "{expected_text} must not claim an old ID"
            );
            assert_ne!(next.prompt.id, fake_old_id);
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn interrupted_write_leaves_previous_drafts_intact_and_ignores_stale_temp_files() {
        let directory = tempfile::tempdir().unwrap();
        let drafts = Drafts::open(directory.path(), NEVER, &tokio::runtime::Handle::current());
        let session_id = SessionId::new();
        let session = key("desk", session_id);

        let prepared = drafts.begin_prompt_send(
            &session,
            "desk".to_owned(),
            session_id,
            "Keep me safe",
            RequestedDelivery::Default(PromptDelivery::Steer),
        );
        drafts.persist_now().await.unwrap();
        drafts.give_back_sent(&session, prepared.sent, "Keep me safe", true);

        // Simulate a leftover truncated temp file from a crash mid-write.
        std::fs::write(directory.path().join(".replacing-crashed.tmp"), b"{ trunc").unwrap();

        let reopened = Drafts::open(directory.path(), NEVER, &tokio::runtime::Handle::current());
        assert_eq!(reopened.get(&session).text, "Keep me safe");
        reopened.set(&session, String::new(), 0);
        let retry = reopened.begin_prompt_send(
            &session,
            "desk".to_owned(),
            session_id,
            "Keep me safe",
            RequestedDelivery::Default(PromptDelivery::Steer),
        );
        assert!(retry.was_uncertain);
        assert_eq!(retry.prompt.id, prepared.prompt.id);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn editing_or_emptying_and_retyping_clears_uncertain_prompt_id() {
        let directory = tempfile::tempdir().unwrap();
        let drafts = Drafts::open(directory.path(), NEVER, &tokio::runtime::Handle::current());
        let session_id = SessionId::new();
        let session = key("desk", session_id);

        let first = drafts.begin_prompt_send(
            &session,
            "desk".to_owned(),
            session_id,
            "Original",
            RequestedDelivery::Default(PromptDelivery::Steer),
        );
        drafts.give_back_sent(&session, first.sent, "Original", true);
        let version = drafts.get(&session).version;

        // Editing and even reverting back to the original text starts a new prompt.
        drafts.set(&session, "Original edited".to_owned(), version);
        drafts.set(&session, "Original".to_owned(), version);
        drafts.write_now();
        assert_eq!(
            kept_in(directory.path()).get(&session).unwrap().uncertain,
            None
        );
        drafts.set(&session, String::new(), version);
        let after_edit = drafts.begin_prompt_send(
            &session,
            "desk".to_owned(),
            session_id,
            "Original",
            RequestedDelivery::Default(PromptDelivery::Steer),
        );
        assert!(!after_edit.was_uncertain);
        assert_ne!(after_edit.prompt.id, first.prompt.id);

        // Emptying and pasting/typing the same text starts a new prompt too.
        drafts.give_back_sent(&session, after_edit.sent, "Original", true);
        let version = drafts.get(&session).version;
        drafts.set(&session, String::new(), version);
        drafts.set(&session, "Original".to_owned(), version);
        let after_clear = drafts.begin_prompt_send(
            &session,
            "desk".to_owned(),
            session_id,
            "Original",
            RequestedDelivery::Default(PromptDelivery::Steer),
        );
        assert!(!after_clear.was_uncertain);
        assert_ne!(after_clear.prompt.id, after_edit.prompt.id);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn remote_removal_immediately_erases_uncertain_and_pending_session_prompts() {
        let directory = tempfile::tempdir().unwrap();
        let drafts = Drafts::open(directory.path(), NEVER, &tokio::runtime::Handle::current());
        let (desk_sid, lab_sid) = (SessionId::new(), SessionId::new());
        let (desk, lab) = (key("desk", desk_sid), key("lab", lab_sid));

        let desk_p = drafts.begin_prompt_send(
            &desk,
            "desk".to_owned(),
            desk_sid,
            "Keep desk",
            RequestedDelivery::Default(PromptDelivery::Steer),
        );
        drafts.give_back_sent(&desk, desk_p.sent, "Keep desk", true);
        let lab_p = drafts.begin_prompt_send(
            &lab,
            "lab".to_owned(),
            lab_sid,
            "Remove lab",
            RequestedDelivery::Explicit(PromptDelivery::Queue),
        );
        drafts.persist_now().await.unwrap();
        assert!(kept_in(directory.path()).contains_key(&lab));

        drafts.keep_remotes(&["desk".to_owned()]);
        // Persisted immediately without waiting for write_now().
        assert!(!kept_in(directory.path()).contains_key(&lab));
        assert!(kept_in(directory.path()).contains_key(&desk));
        assert_eq!(drafts.get(&lab), Draft::default());
        assert!(!drafts.maybe_sent(&lab));
        let fresh = drafts.begin_prompt_send(
            &lab,
            "lab".to_owned(),
            lab_sid,
            "Remove lab",
            RequestedDelivery::Explicit(PromptDelivery::Queue),
        );
        assert!(!fresh.was_uncertain);
        assert_ne!(fresh.prompt.id, lab_p.prompt.id);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn simultaneous_windows_share_uncertain_prompt_identity_and_respect_newer_edits() {
        let directory = tempfile::tempdir().unwrap();
        let drafts = Drafts::open(directory.path(), NEVER, &tokio::runtime::Handle::current());
        let session_id = SessionId::new();
        let session = key("desk", session_id);
        let (w1, w2) = (Some(1), Some(2));

        let first = drafts.begin_prompt_send(
            &session,
            "desk".to_owned(),
            session_id,
            "Check metrics",
            RequestedDelivery::Default(PromptDelivery::Steer),
        );
        drafts.give_back_sent(&session, first.sent, "Check metrics", true);
        let v1 = drafts.get_for(&session, w1).version;
        // Both windows echo the given-back text via take().
        drafts.set_for(&session, "Check metrics".to_owned(), v1, None, w1);
        drafts.set_for(&session, "Check metrics".to_owned(), v1, None, w2);

        // Window 2 explicitly retries unchanged -> reuses the original ID.
        drafts.set_for(&session, String::new(), v1, None, w2);
        let retry = drafts.begin_prompt_send(
            &session,
            "desk".to_owned(),
            session_id,
            "Check metrics",
            RequestedDelivery::Default(PromptDelivery::Steer),
        );
        assert!(retry.was_uncertain);
        assert_eq!(retry.prompt.id, first.prompt.id);

        // Reply lost again; now Window 2 edits to a newer draft -> invalidates old ID.
        drafts.give_back_sent(&session, retry.sent, "Check metrics", true);
        let v2 = drafts.get_for(&session, w2).version;
        drafts.set_for(&session, "Check metrics and logs".to_owned(), v2, None, w2);
        let newer = drafts.begin_prompt_send(
            &session,
            "desk".to_owned(),
            session_id,
            "Check metrics and logs",
            RequestedDelivery::Default(PromptDelivery::Steer),
        );
        assert!(!newer.was_uncertain);
        assert_ne!(newer.prompt.id, first.prompt.id);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn simultaneous_window_echo_between_empty_and_send_preserves_retry_id() {
        let directory = tempfile::tempdir().unwrap();
        let drafts = Drafts::open(directory.path(), NEVER, &tokio::runtime::Handle::current());
        let session_id = SessionId::new();
        let session = key("desk", session_id);
        let (w1, w2) = (Some(1), Some(2));

        let first = drafts.begin_prompt_send(
            &session,
            "desk".to_owned(),
            session_id,
            "Retry me",
            RequestedDelivery::Default(PromptDelivery::Steer),
        );
        drafts.give_back_sent(&session, first.sent, "Retry me", true);
        let v1 = drafts.get_for(&session, w1).version;

        // Window 1 clears its composer right before calling `send(...)`.
        drafts.set_for(&session, String::new(), v1, None, w1);
        // Before Window 1 reaches `begin_prompt_send`, Window 2's `followDraft()`
        // echoes the unchanged given-back text.
        drafts.set_for(&session, "Retry me".to_owned(), v1, None, w2);
        let retry = drafts.begin_prompt_send(
            &session,
            "desk".to_owned(),
            session_id,
            "Retry me",
            RequestedDelivery::Default(PromptDelivery::Steer),
        );
        assert!(retry.was_uncertain);
        assert_eq!(
            retry.prompt.id, first.prompt.id,
            "window 2 echo must not wipe window 1's pending retry identity"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn sole_send_reconstructs_persisted_delivery_while_explicit_switch_starts_new_prompt() {
        let directory = tempfile::tempdir().unwrap();
        let drafts = Drafts::open(directory.path(), NEVER, &tokio::runtime::Handle::current());
        let session_id = SessionId::new();
        let session = key("desk", session_id);

        // 1. Queued prompt retried via sole Send (e.g. idle or pre-snapshot) reconstructs Queue + ID.
        let queued = drafts.begin_prompt_send(
            &session,
            "desk".to_owned(),
            session_id,
            "Queued prompt",
            RequestedDelivery::Explicit(PromptDelivery::Queue),
        );
        drafts.give_back_sent(&session, queued.sent, "Queued prompt", true);
        drafts.set(&session, String::new(), drafts.get(&session).version);
        let retried_default = drafts.begin_prompt_send(
            &session,
            "desk".to_owned(),
            session_id,
            "Queued prompt",
            RequestedDelivery::Default(PromptDelivery::Steer),
        );
        assert!(retried_default.was_uncertain);
        assert_eq!(retried_default.prompt.id, queued.prompt.id);
        assert_eq!(retried_default.prompt.delivery, PromptDelivery::Queue);

        // 2. Idle Steer prompt retried via sole Send when non-steering provider is now working (Default(Queue)) reconstructs Steer + ID.
        drafts.answered(&session, retried_default.sent);
        let steered = drafts.begin_prompt_send(
            &session,
            "desk".to_owned(),
            session_id,
            "Steered prompt",
            RequestedDelivery::Default(PromptDelivery::Steer),
        );
        drafts.give_back_sent(&session, steered.sent, "Steered prompt", true);
        drafts.set(&session, String::new(), drafts.get(&session).version);
        let retried_acp = drafts.begin_prompt_send(
            &session,
            "desk".to_owned(),
            session_id,
            "Steered prompt",
            RequestedDelivery::Default(PromptDelivery::Queue),
        );
        assert!(retried_acp.was_uncertain);
        assert_eq!(retried_acp.prompt.id, steered.prompt.id);
        assert_eq!(retried_acp.prompt.delivery, PromptDelivery::Steer);

        // 3. Explicit switch from Queue to Steer (while working on a steering provider) starts a new prompt.
        drafts.answered(&session, retried_acp.sent);
        let queued2 = drafts.begin_prompt_send(
            &session,
            "desk".to_owned(),
            session_id,
            "Switch me",
            RequestedDelivery::Explicit(PromptDelivery::Queue),
        );
        drafts.give_back_sent(&session, queued2.sent, "Switch me", true);
        drafts.set(&session, String::new(), drafts.get(&session).version);
        let switched = drafts.begin_prompt_send(
            &session,
            "desk".to_owned(),
            session_id,
            "Switch me",
            RequestedDelivery::Explicit(PromptDelivery::Steer),
        );
        assert!(!switched.was_uncertain);
        assert_ne!(switched.prompt.id, queued2.prompt.id);
        assert_eq!(switched.prompt.delivery, PromptDelivery::Steer);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn landing_session_start_keeps_separate_from_session_prompt_ids() {
        let directory = tempfile::tempdir().unwrap();
        let drafts = Drafts::open(directory.path(), NEVER, &tokio::runtime::Handle::current());
        let landing = beginning_key();
        let sent = drafts.sending(landing, "Start fresh", Some("desk".to_owned()));
        drafts.write_now();
        let entry = kept_in(directory.path()).remove(landing).unwrap();
        assert_eq!(entry.text, "Start fresh");
        assert_eq!(entry.remote.as_deref(), Some("desk"));
        assert!(entry.maybe_sent);
        assert!(entry.pending.is_empty());
        assert_eq!(entry.uncertain, None);
        drafts.answered(landing, sent);
        assert!(kept_in(directory.path()).is_empty());
    }
}
