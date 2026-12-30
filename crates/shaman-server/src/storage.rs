//! Durable server state behind a domain-oriented repository seam.

use std::{
    collections::{HashMap, HashSet},
    fmt,
    path::{Path, PathBuf},
    sync::Arc,
};

use diesel::{
    OptionalExtension, QueryableByName, SqliteConnection,
    connection::SimpleConnection,
    prelude::*,
    sql_types::{BigInt, Text},
};
use diesel_migrations::{EmbeddedMigrations, MigrationHarness, embed_migrations};
use serde::{Deserialize, Serialize};

use crate::{
    model_catalog::RememberedProviderCatalog,
    protocol::{
        AgentSelection, CheckoutAssociation, ExecutionDirectory, PromptId, ProviderId,
        RepositoryLocation, SessionId, SessionSnapshot, SessionSummary, SessionTimestamp,
        TranscriptItem, UnreadableSessionSummary, Workspace, WorkspaceDescription, WorkspaceId,
    },
    provider::{ProviderResumeState, ProviderSubagentId},
    runtime::protect_current_user_file,
};

mod activity_rows;
mod attachment_table;
mod clone_staging_table;
mod errand_table;
pub(crate) use errand_table::ErrandReading;
mod forge_pin_table;
mod issue_tables;
pub(crate) use issue_tables::SavedViews;
mod landing_memory_table;
mod memory_table;
mod pull_request_link_table;
mod pull_request_watch_table;
pub(crate) use pull_request_watch_table::{Delivery, StoredPullRequestWatch, StoredServerWatches};
mod remote_subagent_table;
pub(crate) use remote_subagent_table::RemoteSubagentRow;
mod rows;
mod unsaved;
mod visual_table;
mod writer;

pub(crate) use visual_table::{NewPublishedVisual, NewVisualAsset};

pub(crate) use activity_rows::{ActivityRowSink, ActivityTallyRow, Spelled};
pub(crate) use unsaved::{
    AddedActivity, HeldDiffs, LocationLanding, SaveLanded, SessionRows, SettledActivity, Unsaved,
};
pub(crate) use writer::{
    Deletion, HeldSessions, IDLE_FLUSH_DELAY, SAVE_RETRY_INTERVAL, StorageSink, StorageWriter,
    TakenSaves, is_turn_boundary,
};

use rows::{
    ActivityRow, ContextBreakdownRow, FileChangeDiffsRow, LandingAgentSelectionRow, MessageRow,
    ModelCatalogRow, MovedPayload, OnboardedRow, PromptRow, ProviderResumeStateRow,
    ProviderSubagentIdentityRow, SessionRow, StoredRows, TurnRow, WorkspaceRow,
};

pub(crate) const DATABASE_FILE: &str = "shaman.db";
const CURRENT_SCHEMA_VERSION: &str = "20261222000000";
const MIGRATIONS: EmbeddedMigrations = embed_migrations!("migrations");

diesel::table! {
    sessions (id) {
        id -> Text,
        title -> Text,
        icon -> Nullable<Text>,
        settled_at -> Nullable<BigInt>,
        viewed_at -> Nullable<BigInt>,
        created_at -> BigInt,
        updated_at -> BigInt,
        workspace -> Text,
        agent_selection -> Nullable<Text>,
        agent_selection_availability -> Text,
        status -> Text,
        revision -> BigInt,
        parent_session_id -> Nullable<Text>,
        context_fill -> Nullable<Text>,
        brokered -> Bool,
        remote_parent -> Nullable<Text>,
        prompt_cache -> Nullable<Text>,
        heard_peers -> Nullable<Text>,
        issue_context -> Nullable<Text>,
        pull_request_context -> Nullable<Text>,
    }
}

diesel::table! {
    attachments (id) {
        id -> Text,
        mime_type -> Text,
        byte_length -> BigInt,
        width -> Nullable<BigInt>,
        height -> Nullable<BigInt>,
        created_at -> BigInt,
        referenced_at -> BigInt,
        bytes -> Binary,
    }
}

diesel::table! {
    session_attachments (session_id, attachment_id) {
        session_id -> Text,
        attachment_id -> Text,
    }
}

diesel::allow_tables_to_appear_in_same_query!(attachments, session_attachments);

diesel::table! {
    landing_agent_selection (singleton) {
        singleton -> Integer,
        selection -> Text,
    }
}

diesel::table! {
    onboarded (singleton) {
        singleton -> Integer,
        record -> Text,
    }
}

diesel::table! {
    model_catalog (provider) {
        provider -> Text,
        payload -> Text,
        discovered_at -> BigInt,
    }
}

diesel::table! {
    workspaces (id) {
        id -> Text,
        icon -> Nullable<Text>,
        created_at -> BigInt,
        updated_at -> BigInt,
        description -> Nullable<Text>,
        description_set -> Bool,
        path -> Nullable<Text>,
        provenance -> Text,
        presentation -> Nullable<Text>,
    }
}

diesel::table! {
    provider_resume_states (session_id, provider) {
        session_id -> Text,
        provider -> Text,
        payload -> Text,
    }
}

diesel::table! {
    provider_subagent_identities (session_id) {
        session_id -> Text,
        provider -> Text,
        subagent_id -> Text,
    }
}

diesel::table! {
    memories (id) {
        id -> BigInt,
        title -> Text,
        body -> Text,
        tags -> Text,
        stored_at -> BigInt,
        changed_at -> BigInt,
    }
}

diesel::table! {
    prompts (id) {
        id -> Text,
        session_id -> Text,
        row_order -> BigInt,
        admission_order -> BigInt,
        payload -> Text,
    }
}

diesel::table! {
    turns (id) {
        id -> Text,
        session_id -> Text,
        prompt_id -> Nullable<Text>,
        row_order -> BigInt,
        payload -> Text,
    }
}

diesel::table! {
    messages (id) {
        id -> Text,
        session_id -> Text,
        turn_id -> Text,
        row_order -> BigInt,
        transcript_order -> BigInt,
        payload -> Text,
    }
}

diesel::table! {
    file_change_diffs (activity_id) {
        activity_id -> Text,
        session_id -> Text,
        payload -> Text,
    }
}

diesel::table! {
    session_context_breakdowns (session_id) {
        session_id -> Text,
        payload -> Text,
    }
}

diesel::table! {
    activities (id) {
        id -> Text,
        session_id -> Text,
        turn_id -> Nullable<Text>,
        row_order -> BigInt,
        transcript_order -> BigInt,
        payload -> Text,
    }
}

diesel::table! {
    session_visuals (id) {
        id -> Text,
        session_id -> Text,
        title -> Text,
        description -> Text,
        viewport_width -> BigInt,
        content_width -> BigInt,
        content_height -> BigInt,
        captured_height -> BigInt,
        truncated -> Integer,
        horizontal_overflow -> Integer,
        still_mime_type -> Text,
        still_width -> BigInt,
        still_height -> BigInt,
        still_bytes -> Binary,
        document_html -> Binary,
        created_at -> BigInt,
    }
}

diesel::table! {
    visual_asset_blobs (content_hash) {
        content_hash -> Text,
        mime_type -> Text,
        byte_length -> BigInt,
        bytes -> Binary,
        created_at -> BigInt,
    }
}

diesel::table! {
    session_visual_assets (visual_id, asset_key) {
        visual_id -> Text,
        asset_key -> Text,
        content_hash -> Text,
    }
}

diesel::allow_tables_to_appear_in_same_query!(
    session_visuals,
    session_visual_assets,
    visual_asset_blobs
);

#[derive(Clone)]
pub(crate) struct StorageRepository {
    database_path: Arc<PathBuf>,
    /// How long after it was last uploaded or bound an Attachment is left in
    /// place, whether or not any Session references it: neither the deletion
    /// of the last Session referencing it nor the orphan sweep reclaims it
    /// sooner.
    attachment_grace: std::time::Duration,
    /// How long the writer, idle and with no Session work to flush, waits
    /// between sweeps of orphaned Attachments.
    attachment_sweep_interval: std::time::Duration,
    /// When orphaned Attachments were last swept, by the clock, in the
    /// milliseconds `referenced_at` is stored in; zero before the first
    /// sweep. Shared by every handle on this repository, so a sweep at start
    /// and one in the writer both count.
    attachments_swept_at: Arc<std::sync::atomic::AtomicI64>,
    /// How long the writer, holding a Session storage refused to save, waits
    /// before an idle tick tries it again.
    save_retry_interval: std::time::Duration,
    /// How long the writer waits without a command before an idle tick, and
    /// how long nothing held must have moved for that tick to take saves.
    idle_flush_delay: std::time::Duration,
    /// Where the time an Attachment's grace and the sweep interval are
    /// measured by is read.
    clock: crate::clock::ServerClock,
}

#[derive(Clone)]
pub(crate) struct PersistedSession {
    pub(crate) summary: SessionSummary,
    pub(crate) snapshot: SessionSnapshot,
    pub(crate) resume_states: HashMap<ProviderId, ProviderResumeState>,
    /// Set exactly on a Subagent's child Session: the Provider's own identity
    /// for the Subagent it is, stored with it from its spawn.
    pub(crate) subagent_identity: Option<StoredSubagentIdentity>,
    /// Whether the Session is a brokered Subagent's, which gives it a
    /// Provider actor of its own (ADR 0035). Fixed at the spawn and stored
    /// with the Session, so the next process routes its Provider work the way
    /// this one did.
    pub(crate) brokered: bool,
    /// Where the Session's Agent last worked, while the Session has Moved
    /// since and its Agent has yet to be told (ADR 0059).
    pub(crate) moved_from: Option<crate::protocol::ExecutionDirectory>,
    /// The Peers whose words the Session has taken, by their fingerprints
    /// (ADR-0107).
    pub(crate) heard_peers: std::collections::BTreeSet<String>,
    /// What its Agent is owed of the issues it was started from, until its
    /// first Turn begins (ADR-0110).
    pub(crate) issue_context: Option<crate::provider::IssueContext>,
    /// What its Agent is owed of the pull request it was begun on, until its
    /// first Turn begins.
    pub(crate) pull_request_context: Option<crate::provider::PullRequestContext>,
    /// The Watches of the pull requests it links (ADR-0111).
    pub(crate) server_watches: StoredServerWatches,
}

impl PersistedSession {
    /// A Session just created, before its Provider has kept anything for it:
    /// no Resume State, and — until the caller says otherwise — nothing its
    /// spawn fixed about it, as for a top-level Session.
    #[cfg(test)]
    pub(crate) fn created(summary: SessionSummary, snapshot: SessionSnapshot) -> Self {
        Self {
            summary,
            snapshot,
            resume_states: HashMap::new(),
            subagent_identity: None,
            brokered: false,
            moved_from: None,
            heard_peers: Default::default(),
            issue_context: None,
            pull_request_context: None,
            server_watches: Default::default(),
        }
    }
}

/// The Provider's own identity for the Subagent a child Session is — Claude's
/// task id, Codex's child thread id — beside the Provider that minted it, which
/// is the only one that can name it again. A resume after a restart names the
/// Subagent by it, and this is what finds the Session that resume continues
/// (ADR 0031).
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct StoredSubagentIdentity {
    pub(crate) provider: ProviderId,
    pub(crate) subagent_id: ProviderSubagentId,
}

/// How a Workspace's Icon or Description is written: only into an absence,
/// as a derivation's is, or over whatever the table holds, as a choice's is.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum WorkspaceWrite {
    FillAbsence,
    Replace,
}

/// A moment as a `BIGINT` column holds it.
fn stamp_column(stamp: SessionTimestamp) -> i64 {
    i64::try_from(stamp.0).unwrap_or(i64::MAX)
}

/// One entry of the Workspace Registry, as the `workspaces` table holds it
/// (ADR 0051): the path the Workspace is presented by — its presented root,
/// as it was last resolved — and how that path presents it, the Icon and
/// the Description it owns for itself, each absent until one lands, and how
/// it came to be known. Its Repository is no part of it: that is resolved
/// fresh from the path.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct StoredWorkspace {
    pub(crate) icon: Option<String>,
    pub(crate) description: Option<WorkspaceDescription>,
    /// Absent only for an entry that predates rows keeping a path, or whose
    /// path no column can spell, until a Session presents it afresh.
    pub(crate) path: Option<PathBuf>,
    /// Absent where it is not known: for an entry that predates the
    /// Registry and that no Session presents.
    pub(crate) presentation: Option<WorkspacePresentation>,
    pub(crate) provenance: WorkspaceProvenance,
}

impl StoredWorkspace {
    /// An entry made just now, known by `provenance`, presented nowhere yet
    /// and carrying nothing.
    pub(crate) fn known_by(provenance: WorkspaceProvenance) -> Self {
        Self {
            icon: None,
            description: None,
            path: None,
            presentation: None,
            provenance,
        }
    }
}

/// How the path a Workspace is presented by presents it: as a directory
/// outside source control, or as its Repository's main root, its bare root,
/// or — where its main checkout is not known — its repository metadata
/// location (see the **Workspace** glossary entry). Kept beside the path, so
/// an entry is named as a Session working there names it without its
/// Repository being read again.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum WorkspacePresentation {
    Directory,
    MainRoot,
    BareRoot,
    RepositoryMetadata,
}

impl WorkspacePresentation {
    /// How `workspace`, as it was resolved, is presented by its path.
    pub(crate) fn of(workspace: &Workspace) -> Self {
        match workspace
            .repository
            .as_deref()
            .map(|repository| &repository.location)
        {
            None => Self::Directory,
            Some(RepositoryLocation::Main { .. }) => Self::MainRoot,
            Some(RepositoryLocation::Bare { .. }) => Self::BareRoot,
            Some(RepositoryLocation::UnknownMain) => Self::RepositoryMetadata,
            Some(RepositoryLocation::Unknown) => Self::RepositoryMetadata,
        }
    }
}

/// How a Workspace came to be known to this Server: the way its Registry
/// entry was first made, which every later sighting leaves as it was (ADR
/// 0051). Stored as JSON, so a way that must say more than its name — the
/// Workspace Root a discovery found it under — carries it beside the name.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum WorkspaceProvenance {
    /// A Session began there, or was found working there when its directory
    /// was resolved again.
    Session,
    /// A Sidekick Cloned it directly within a Workspace Root.
    Cloned,
    /// Someone described it, or chose its Icon, before any Session worked
    /// there.
    Description,
    /// Discovery found it directly within the Workspace Root `root`, spelled
    /// as the Setting naming the Roots spelled it then.
    Discovered { root: String },
}

pub(crate) struct StoredResumeState {
    pub(crate) session_id: SessionId,
    pub(crate) provider: ProviderId,
    pub(crate) resume_state: ProviderResumeState,
}

#[derive(Default)]
pub(crate) struct RestoredSessions {
    pub(crate) readable: Vec<PersistedSession>,
    pub(crate) unreadable: Vec<UnreadableStoredSession>,
    pub(crate) deferred: Option<DeferredSessions>,
    /// What each Session's Agents may change on a Forge, as it was pinned.
    pub(crate) forge_pins: HashMap<SessionId, Vec<crate::sessions::PinnedRemote>>,
}

/// Catalog facts that remain trustworthy when a Session's full stored shape
/// cannot be decoded. Location facts let automatic Worktree removal preserve
/// a possible reference until the unreadable Session is explicitly deleted.
pub(crate) struct UnreadableStoredSession {
    pub(crate) summary: UnreadableSessionSummary,
    pub(crate) checkout: Option<CheckoutAssociation>,
    pub(crate) execution_directory: Option<ExecutionDirectory>,
    /// The fingerprint of the Peer owning it, where a Peer's Session spawned
    /// it (ADR 0095), so that Peer's Pairing ending deletes it too.
    pub(crate) peer_fingerprint: Option<String>,
}

pub(crate) struct DeferredSessions {
    pub(crate) repository: StorageRepository,
    pub(crate) sessions: HashSet<SessionId>,
    pub(crate) parents: HashMap<SessionId, Option<SessionId>>,
    pub(crate) child_ids: HashSet<SessionId>,
}

#[derive(Debug)]
pub(crate) enum StorageError {
    InvalidDatabasePath(PathBuf),
    Open {
        path: PathBuf,
        message: String,
    },
    NewerSchema {
        database_version: String,
        binary_version: &'static str,
    },
    Migration(String),
    Read(String),
    InvalidSession {
        session_id: String,
        message: String,
    },
    Write {
        session_id: SessionId,
        message: String,
    },
    WriteLandingAgentSelection(String),
    WriteLandingMemory(String),
    WriteOnboarded(String),
    WriteModelCatalog(String),
    WriteWorkspaceIcon(String),
    WriteWorkspaceDescription(String),
    WriteWorkspaceEntry(String),
    WriteAttachment(String),
    WriteMemory(String),
    WriteErrand(String),
    WriteRemoteSubagent(String),
    WriteSavedView(String),
    WriteForgePin(String),
    BlockingTask {
        operation: &'static str,
        message: String,
    },
    WriterTask(String),
}

impl fmt::Display for StorageError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidDatabasePath(path) => {
                write!(formatter, "database path is not valid UTF-8: {path:?}")
            }
            Self::Open { path, message } => {
                write!(formatter, "open Session database {path:?}: {message}")
            }
            Self::NewerSchema {
                database_version,
                binary_version,
            } => write!(
                formatter,
                "Session database schema {database_version} is newer than this Shaman binary (latest supported schema {binary_version})"
            ),
            Self::Migration(message) => {
                write!(formatter, "apply Session database migrations: {message}")
            }
            Self::Read(message) => write!(formatter, "read persisted Sessions: {message}"),
            Self::InvalidSession {
                session_id,
                message,
            } => write!(
                formatter,
                "decode persisted Session {session_id}: {message}"
            ),
            Self::Write {
                session_id,
                message,
            } => write!(formatter, "save Session {session_id}: {message}"),
            Self::WriteLandingAgentSelection(message) => {
                write!(formatter, "save landing Agent Selection: {message}")
            }
            Self::WriteLandingMemory(message) => {
                write!(formatter, "save what the Landing remembers: {message}")
            }
            Self::WriteOnboarded(message) => {
                write!(
                    formatter,
                    "save that this Server has been onboarded: {message}"
                )
            }
            Self::WriteModelCatalog(message) => {
                write!(formatter, "save remembered Model Catalog: {message}")
            }
            Self::WriteWorkspaceIcon(message) => {
                write!(formatter, "save a Workspace Icon: {message}")
            }
            Self::WriteWorkspaceDescription(message) => {
                write!(formatter, "save a Workspace Description: {message}")
            }
            Self::WriteWorkspaceEntry(message) => {
                write!(formatter, "save a Workspace Registry entry: {message}")
            }
            Self::WriteAttachment(message) => write!(formatter, "save an Attachment: {message}"),
            Self::WriteMemory(message) => write!(formatter, "save a Memory: {message}"),
            Self::WriteErrand(message) => write!(formatter, "record an Errand: {message}"),
            Self::WriteSavedView(message) => write!(formatter, "save a Saved View: {message}"),
            Self::WriteForgePin(message) => {
                write!(formatter, "pin what a Session may change: {message}")
            }
            Self::WriteRemoteSubagent(message) => {
                write!(formatter, "record a remote brokered subagent: {message}")
            }
            Self::BlockingTask { operation, message } => write!(
                formatter,
                "Session repository {operation} task failed: {message}"
            ),
            Self::WriterTask(message) => {
                write!(formatter, "Session writer task failed: {message}")
            }
        }
    }
}

impl std::error::Error for StorageError {}

impl StorageRepository {
    /// The diffs storage holds for the File Change `activity_id` of the
    /// Session `session_id`, where it holds any (ADR-0085).
    pub(crate) async fn file_change_diffs(
        &self,
        session_id: SessionId,
        activity_id: crate::protocol::ActivityId,
    ) -> Result<Option<crate::protocol::FileChangeDiffs>, StorageError> {
        let path = self.database_path.clone();
        on_blocking_task("read File Change diffs", move || {
            let mut connection = connect(&path)?;
            let row = file_change_diffs::table
                .filter(file_change_diffs::activity_id.eq(activity_id.to_string()))
                .filter(file_change_diffs::session_id.eq(session_id.to_string()))
                .select(FileChangeDiffsRow::as_select())
                .first::<FileChangeDiffsRow>(&mut connection)
                .optional()
                .map_err(|error| StorageError::Read(error.to_string()))?;
            row.map(FileChangeDiffsRow::into_diffs).transpose()
        })
        .await
    }

    /// The latest Context Breakdown storage holds for `session_id`, where it
    /// holds one. An unreadable payload is treated as absent rather than a
    /// storage failure, since a breakdown is best-effort telemetry.
    pub(crate) async fn context_breakdown(
        &self,
        session_id: SessionId,
    ) -> Result<Option<crate::protocol::ContextBreakdown>, StorageError> {
        let path = self.database_path.clone();
        on_blocking_task("read Context Breakdown", move || {
            let mut connection = connect(&path)?;
            let row = session_context_breakdowns::table
                .filter(session_context_breakdowns::session_id.eq(session_id.to_string()))
                .select(ContextBreakdownRow::as_select())
                .first::<ContextBreakdownRow>(&mut connection)
                .optional()
                .map_err(|error| StorageError::Read(error.to_string()))?;
            Ok(row.and_then(ContextBreakdownRow::into_breakdown))
        })
        .await
    }

    pub(crate) async fn open(data_root: &Path) -> Result<Self, StorageError> {
        let repository = Self {
            database_path: Arc::new(data_root.join(DATABASE_FILE)),
            attachment_grace: crate::attachments::ATTACHMENT_GRACE,
            attachment_sweep_interval: crate::attachments::ATTACHMENT_SWEEP_INTERVAL,
            attachments_swept_at: Arc::default(),
            save_retry_interval: SAVE_RETRY_INTERVAL,
            idle_flush_delay: IDLE_FLUSH_DELAY,
            clock: crate::clock::ServerClock::default(),
        };
        let database_path = repository.database_path.as_ref().clone();
        on_blocking_task("startup", move || initialize_database(&database_path)).await?;
        Ok(repository)
    }

    /// Leaves an Attachment in place for `grace` after it was last uploaded
    /// or bound, even once no Session references it.
    pub(crate) fn with_attachment_grace(mut self, grace: std::time::Duration) -> Self {
        self.attachment_grace = grace;
        self
    }

    /// Sweeps orphaned Attachments at least every `interval` while the
    /// writer has no Session work to flush.
    pub(crate) fn with_attachment_sweep_interval(mut self, interval: std::time::Duration) -> Self {
        self.attachment_sweep_interval = interval;
        self
    }

    /// Has the writer's idle ticks try a Session storage refused to save
    /// again every `interval`.
    pub(crate) fn with_save_retry_interval(mut self, interval: std::time::Duration) -> Self {
        self.save_retry_interval = interval;
        self
    }

    /// Has the writer go idle, and take what the held Sessions owe, only once
    /// `delay` passes without a command and with nothing held moving, so a
    /// test can keep idle ticks from landing saves it means to hand over
    /// itself.
    #[cfg(test)]
    pub(crate) fn with_idle_flush_delay(mut self, delay: std::time::Duration) -> Self {
        self.idle_flush_delay = delay;
        self
    }

    /// Measures an Attachment's grace and the sweep interval by `clock`.
    pub(crate) fn with_clock(mut self, clock: crate::clock::ServerClock) -> Self {
        self.clock = clock;
        self
    }

    pub(crate) async fn load_sessions(&self) -> Result<RestoredSessions, StorageError> {
        let repository = self.clone();
        on_blocking_task("loading", move || load_sessions(repository)).await
    }

    pub(crate) async fn session_exists(&self, session_id: SessionId) -> Result<bool, StorageError> {
        let path = self.database_path.clone();
        on_blocking_task("check session exists", move || {
            let mut connection = connect(&path)?;
            diesel::select(diesel::dsl::exists(
                sessions::table.filter(sessions::id.eq(session_id.to_string())),
            ))
            .get_result(&mut connection)
            .map_err(|error| StorageError::Read(error.to_string()))
        })
        .await
    }

    pub(crate) async fn session(
        &self,
        session_id: SessionId,
    ) -> Result<Option<PersistedSession>, StorageError> {
        let path = self.database_path.clone();
        on_blocking_task("hydrate Session", move || {
            let mut connection = connect(&path)?;
            let row = sessions::table
                .filter(sessions::id.eq(session_id.to_string()))
                .select(SessionRow::as_select())
                .first(&mut connection)
                .optional()
                .map_err(|error| StorageError::Read(error.to_string()))?;
            row.map(|row| load_session(&mut connection, row))
                .transpose()
        })
        .await
    }

    pub(crate) async fn prompt_session(
        &self,
        prompt_id: PromptId,
    ) -> Result<Option<SessionId>, StorageError> {
        let path = self.database_path.clone();
        on_blocking_task("find Prompt owner", move || {
            let mut connection = connect(&path)?;
            let id = prompts::table
                .filter(prompts::id.eq(prompt_id.to_string()))
                .select(prompts::session_id)
                .first::<String>(&mut connection)
                .optional()
                .map_err(|error| StorageError::Read(error.to_string()))?;
            id.map(|id| {
                uuid::Uuid::parse_str(&id)
                    .map(SessionId::from_uuid)
                    .map_err(|error| StorageError::InvalidSession {
                        session_id: id,
                        message: error.to_string(),
                    })
            })
            .transpose()
        })
        .await
    }

    pub(crate) async fn landing_agent_selection(
        &self,
    ) -> Result<Option<AgentSelection>, StorageError> {
        let database_path = self.database_path.as_ref().clone();
        on_blocking_task("reading landing Agent Selection", move || {
            let mut connection = connect(&database_path)?;
            let row = landing_agent_selection::table
                .select(LandingAgentSelectionRow::as_select())
                .first::<LandingAgentSelectionRow>(&mut connection)
                .optional()
                .map_err(|error| StorageError::Read(error.to_string()))?;
            // A preference is best-effort stored state. If a future or damaged payload cannot
            // decode, preserve startup and fall back to the Provider's current default.
            Ok(row.and_then(LandingAgentSelectionRow::into_selection))
        })
        .await
    }

    /// Whether this Server has been onboarded. A record that no longer
    /// decodes counts as never having been, as an unreadable landing Agent
    /// Selection counts as none: startup goes on, and the worst it costs is
    /// Onboarding offered once more.
    pub(crate) async fn onboarded(&self) -> Result<bool, StorageError> {
        let database_path = self.database_path.as_ref().clone();
        on_blocking_task(
            "reading whether this Server has been onboarded",
            move || {
                let mut connection = connect(&database_path)?;
                let row = onboarded::table
                    .select(OnboardedRow::as_select())
                    .first::<OnboardedRow>(&mut connection)
                    .optional()
                    .map_err(|error| StorageError::Read(error.to_string()))?;
                Ok(row.and_then(OnboardedRow::into_record).is_some())
            },
        )
        .await
    }

    /// The Model Catalog each Provider served the last time discovery
    /// succeeded, as remembered across restarts. A row that no longer decodes
    /// is left out rather than failing startup: the Provider is asked again as
    /// soon as a client connects.
    pub(crate) async fn model_catalog(
        &self,
    ) -> Result<Vec<RememberedProviderCatalog>, StorageError> {
        let database_path = self.database_path.as_ref().clone();
        on_blocking_task("reading remembered Model Catalog", move || {
            let mut connection = connect(&database_path)?;
            let rows = model_catalog::table
                .select(ModelCatalogRow::as_select())
                .load::<ModelCatalogRow>(&mut connection)
                .map_err(|error| StorageError::Read(error.to_string()))?;
            Ok(rows
                .into_iter()
                .filter_map(ModelCatalogRow::into_remembered)
                .collect())
        })
        .await
    }

    /// The Workspace Registry, as the `workspaces` table holds it: every
    /// Workspace this server has known, by its identity. A row that no
    /// longer decodes is left out rather than failing startup: a Session
    /// working there enters the Workspace again, and the next Session
    /// created there derives what it lacks again, exactly as if none had
    /// ever landed.
    pub(crate) async fn workspaces(
        &self,
    ) -> Result<HashMap<WorkspaceId, StoredWorkspace>, StorageError> {
        let database_path = self.database_path.as_ref().clone();
        on_blocking_task("reading Workspaces", move || {
            let mut connection = connect(&database_path)?;
            let rows = workspaces::table
                .select(WorkspaceRow::as_select())
                .load::<WorkspaceRow>(&mut connection)
                .map_err(|error| StorageError::Read(error.to_string()))?;
            Ok(rows
                .into_iter()
                .filter_map(WorkspaceRow::into_stored)
                .collect())
        })
        .await
    }

    /// The rows recording the Subagents each of `session_ids` spawned, in the
    /// order its Transcript holds them, read alone: nothing else of a
    /// Session's history is read, so a tree can be drawn from Sessions whose
    /// histories stay unread (ADR 0022). A row that no longer decodes is left
    /// out, as it would leave its Subagent's entry nothing to say; reading
    /// the Session's history is what finds it unreadable.
    pub(crate) async fn subagent_rows(
        &self,
        session_ids: Vec<SessionId>,
    ) -> Result<HashMap<SessionId, Vec<crate::protocol::Activity>>, StorageError> {
        let path = self.database_path.clone();
        on_blocking_task("reading Subagent rows", move || {
            let mut connection = connect(&path)?;
            let stored = session_ids
                .iter()
                .map(|id| (id.to_string(), *id))
                .collect::<HashMap<_, _>>();
            let rows = activities::table
                .filter(activities::session_id.eq_any(stored.keys()))
                .filter(diesel::dsl::sql::<diesel::sql_types::Bool>(
                    "json_extract(payload, '$.kind') = 'subagent'",
                ))
                .order((activities::session_id.asc(), activities::row_order.asc()))
                .select(ActivityRow::as_select())
                .load::<ActivityRow>(&mut connection)
                .map_err(|error| StorageError::Read(error.to_string()))?;
            let mut spawned = HashMap::<SessionId, Vec<crate::protocol::Activity>>::new();
            for row in rows {
                let Some(session_id) = stored.get(row.session_id()).copied() else {
                    continue;
                };
                match row.into_activity() {
                    Ok((activity, _)) => spawned.entry(session_id).or_default().push(activity),
                    Err(error) => {
                        tracing::warn!(%session_id, "a Subagent row is unreadable: {error}")
                    }
                }
            }
            Ok(spawned)
        })
        .await
    }

    fn save_model_catalog(
        &self,
        remembered: RememberedProviderCatalog,
    ) -> Result<(), StorageError> {
        let row = ModelCatalogRow::from_remembered(remembered)?;
        let mut connection = connect(&self.database_path)?;
        diesel::insert_into(model_catalog::table)
            .values(&row)
            .on_conflict(model_catalog::provider)
            .do_update()
            .set(&row)
            .execute(&mut connection)
            .map_err(|error| StorageError::WriteModelCatalog(error.to_string()))?;
        Ok(())
    }

    /// Records a Workspace's Icon under `write`'s rule. A derived Icon
    /// ([`WorkspaceWrite::FillAbsence`]) lands only where the row holds none:
    /// the `ON CONFLICT ... WHERE` guard keeps the invariant the Session store
    /// already checked in memory — a landed Icon is never replaced by a
    /// derivation — against a write that reaches the database after a choice
    /// already did, and fills in a row a Description made alone. A chosen
    /// one ([`WorkspaceWrite::Replace`]) lands over whatever stood there.
    /// Only the Icon and `updated_at` move on conflict; `created_at` stays
    /// whatever the row's first write stamped it, and the provenance
    /// whatever made it, `provenance` being only what a row this write makes
    /// is known by.
    fn write_workspace_icon(
        &self,
        workspace_id: WorkspaceId,
        icon: String,
        provenance: &WorkspaceProvenance,
        write: WorkspaceWrite,
    ) -> Result<(), StorageError> {
        let stamp = SessionTimestamp::now();
        let row = WorkspaceRow::from_icon(workspace_id, icon.clone(), provenance, stamp);
        let mut connection = connect(&self.database_path)?;
        let upsert = diesel::insert_into(workspaces::table)
            .values(&row)
            .on_conflict(workspaces::id)
            .do_update()
            .set((
                workspaces::icon.eq(Some(icon)),
                workspaces::updated_at.eq(stamp_column(stamp)),
            ));
        match write {
            // `ON CONFLICT ... DO UPDATE ... WHERE`: named in full, because
            // the trait that adds it would make every other `filter` here
            // ambiguous.
            WorkspaceWrite::FillAbsence => {
                diesel::query_dsl::methods::FilterDsl::filter(upsert, workspaces::icon.is_null())
                    .execute(&mut connection)
            }
            WorkspaceWrite::Replace => upsert.execute(&mut connection),
        }
        .map_err(|error| StorageError::WriteWorkspaceIcon(error.to_string()))?;
        Ok(())
    }

    /// Records a Workspace's Description under `write`'s rule, as
    /// [`Self::write_workspace_icon`] records its Icon: a derived one
    /// ([`WorkspaceWrite::FillAbsence`]) only where the row holds none, so a
    /// Description set or derived before it reached the database stands; a
    /// set one, or none where it was cleared ([`WorkspaceWrite::Replace`]),
    /// over whatever stood there. A cleared Description is stored as no
    /// Description, not set, which is what lets the next derivation fill it.
    /// A row this write makes is known by `provenance`.
    fn write_workspace_description(
        &self,
        workspace_id: WorkspaceId,
        description: Option<WorkspaceDescription>,
        provenance: &WorkspaceProvenance,
        write: WorkspaceWrite,
    ) -> Result<(), StorageError> {
        let stamp = SessionTimestamp::now();
        let row =
            WorkspaceRow::from_description(workspace_id, description.clone(), provenance, stamp);
        let (text, set) = description.map_or((None, false), |description| {
            (Some(description.text), description.set)
        });
        let mut connection = connect(&self.database_path)?;
        let upsert = diesel::insert_into(workspaces::table)
            .values(&row)
            .on_conflict(workspaces::id)
            .do_update()
            .set((
                workspaces::description.eq(text),
                workspaces::description_set.eq(set),
                workspaces::updated_at.eq(stamp_column(stamp)),
            ));
        match write {
            WorkspaceWrite::FillAbsence => diesel::query_dsl::methods::FilterDsl::filter(
                upsert,
                workspaces::description.is_null(),
            )
            .execute(&mut connection),
            WorkspaceWrite::Replace => upsert.execute(&mut connection),
        }
        .map_err(|error| StorageError::WriteWorkspaceDescription(error.to_string()))?;
        Ok(())
    }

    /// Records a Workspace in the Registry as presented at `path`, as
    /// `presentation` says it is: an entry known by `provenance` where it has
    /// none, and otherwise where and how it is presented alone, the entry
    /// keeping how it came to be known and everything it carries. A path no
    /// column can spell is left unsaid, so such a Workspace is presented by
    /// its Sessions alone, as one whose row predates the column is.
    fn write_workspace_entry(
        &self,
        workspace_id: WorkspaceId,
        path: PathBuf,
        presentation: WorkspacePresentation,
        provenance: &WorkspaceProvenance,
    ) -> Result<(), StorageError> {
        let path = path.to_str().map(str::to_owned);
        let presented = path.as_ref().map(|_| presentation);
        let row = WorkspaceRow::entered(
            workspace_id,
            path.clone(),
            presented,
            provenance,
            SessionTimestamp::now(),
        );
        let mut connection = connect(&self.database_path)?;
        let insert = diesel::insert_into(workspaces::table)
            .values(&row)
            .on_conflict(workspaces::id);
        match path {
            Some(path) => insert
                .do_update()
                .set((
                    workspaces::path.eq(Some(path)),
                    workspaces::presentation.eq(Some(rows::json_column(&presentation))),
                ))
                .execute(&mut connection),
            None => insert.do_nothing().execute(&mut connection),
        }
        .map_err(|error| StorageError::WriteWorkspaceEntry(error.to_string()))?;
        Ok(())
    }

    /// Records that a Workspace's Registry entry is known from now on by
    /// `provenance`; an entry not stored is left unstored.
    fn write_workspace_provenance(
        &self,
        workspace_id: WorkspaceId,
        provenance: &WorkspaceProvenance,
    ) -> Result<(), StorageError> {
        let mut connection = connect(&self.database_path)?;
        diesel::update(workspaces::table.find(workspace_id.0))
            .set(workspaces::provenance.eq(rows::json_column(provenance)))
            .execute(&mut connection)
            .map_err(|error| StorageError::WriteWorkspaceEntry(error.to_string()))?;
        Ok(())
    }

    /// Drops a Workspace's Registry entry, its Icon and Description with it.
    fn forget_workspace(&self, workspace_id: WorkspaceId) -> Result<(), StorageError> {
        let mut connection = connect(&self.database_path)?;
        diesel::delete(workspaces::table.find(workspace_id.0))
            .execute(&mut connection)
            .map_err(|error| StorageError::WriteWorkspaceEntry(error.to_string()))?;
        Ok(())
    }

    /// A connection to land Session saves through, one after another.
    fn save_connection(&self) -> Result<SqliteConnection, StorageError> {
        connect(&self.database_path)
    }

    /// Lands one Session's save in a transaction of its own.
    ///
    /// A save that builds on what storage holds finds storage out of step
    /// with the Session where it holds no row the Session's last save wrote,
    /// or already holds one it never did; what storage holds of it can no
    /// longer be built on, and the Session is to be written whole instead.
    fn land_save(&self, connection: &mut SqliteConnection, save: &SessionSave) -> Landing {
        match save_rows(connection, &save.rows) {
            Ok(()) => {
                save.landed.mark();
                Landing::Landed
            }
            Err(SaveRefusal::OutOfStep(found)) => Landing::OutOfStep(found),
            Err(SaveRefusal::Refused(error)) => Landing::Refused(error),
        }
    }

    fn save_location(
        &self,
        session: &crate::protocol::Session,
        landing: LocationLanding,
        revision: crate::protocol::SessionRevision,
    ) -> Result<(), StorageError> {
        let mut connection = connect(&self.database_path)?;
        let revision = i64::try_from(revision.0).map_err(|error| StorageError::Write {
            session_id: session.id,
            message: error.to_string(),
        })?;
        let LocationLanding {
            moved_from,
            added,
            settled,
        } = landing;
        let metadata = SessionRow::session_metadata_payload(session, moved_from.as_ref())?;
        in_transaction(&mut connection, |connection| {
            diesel::update(sessions::table.filter(sessions::id.eq(session.id.to_string())))
                .set((
                    sessions::workspace.eq(metadata),
                    sessions::revision.eq(revision),
                ))
                .execute(connection)?;
            if let Some(SettledActivity(moved)) = &settled {
                diesel::update(activities::table.find(&moved.id))
                    .set(activities::payload.eq(&moved.payload))
                    .execute(connection)?;
            }
            if let Some(AddedActivity(row)) = added {
                diesel::insert_into(activities::table)
                    .values(row)
                    .execute(connection)?;
            }
            Ok(())
        })
        .map_err(|message| StorageError::Write {
            session_id: session.id,
            message,
        })
    }

    /// Deletes a Session's rows, and with them every Attachment it references
    /// that no other Session does and that was last uploaded or bound longer
    /// ago than the grace period. A younger one may be bound by a Prompt still
    /// in admission, so it waits for the orphan sweep instead.
    fn delete_session(&self, session_id: SessionId) -> Result<(), StorageError> {
        let mut connection = connect(&self.database_path)?;
        let id = session_id.to_string();
        let referenced_before = self.grace_cutoff();
        in_transaction(&mut connection, |connection| {
            let joined = attachment_table::session_attachment_ids(connection, &id)?;
            let visual_hashes = visual_table::session_visual_asset_hashes(connection, &id)?;
            diesel::delete(sessions::table.filter(sessions::id.eq(&id))).execute(connection)?;
            attachment_table::delete_unjoined_attachments(connection, &joined, referenced_before)?;
            visual_table::delete_unreferenced_visual_assets(connection, &visual_hashes)?;
            Ok(())
        })
        .map_err(|message| StorageError::Write {
            session_id,
            message,
        })
    }

    #[cfg(test)]
    pub(super) fn delete_session_for_tests(
        &self,
        session_id: SessionId,
    ) -> Result<(), StorageError> {
        self.delete_session(session_id)
    }

    fn save_landing_agent_selection(&self, selection: AgentSelection) -> Result<(), StorageError> {
        let row = LandingAgentSelectionRow::from_selection(selection)?;
        let mut connection = connect(&self.database_path)?;
        diesel::insert_into(landing_agent_selection::table)
            .values(&row)
            .on_conflict(landing_agent_selection::singleton)
            .do_update()
            .set(&row)
            .execute(&mut connection)
            .map_err(|error| StorageError::WriteLandingAgentSelection(error.to_string()))?;
        Ok(())
    }

    /// Records that this Server was onboarded `at`, over any record that no
    /// longer decodes.
    fn save_onboarded(&self, at: SessionTimestamp) -> Result<(), StorageError> {
        let row = OnboardedRow::onboarded_at(at)?;
        let mut connection = connect(&self.database_path)?;
        diesel::insert_into(onboarded::table)
            .values(&row)
            .on_conflict(onboarded::singleton)
            .do_update()
            .set(&row)
            .execute(&mut connection)
            .map_err(|error| StorageError::WriteOnboarded(error.to_string()))?;
        Ok(())
    }

    fn save_resume_state(&self, state: &StoredResumeState) -> Result<(), StorageError> {
        let session_id = state.session_id;
        let row = ProviderResumeStateRow::from_resume_state(state)?;
        let mut connection = connect(&self.database_path)?;
        diesel::insert_into(provider_resume_states::table)
            .values(&row)
            .on_conflict((
                provider_resume_states::session_id,
                provider_resume_states::provider,
            ))
            .do_update()
            .set(provider_resume_states::payload.eq(&row.payload))
            .execute(&mut connection)
            .map_err(|error| StorageError::Write {
                session_id,
                message: error.to_string(),
            })?;
        Ok(())
    }

    fn save_context_breakdown(
        &self,
        session_id: SessionId,
        breakdown: Option<&crate::protocol::ContextBreakdown>,
    ) -> Result<(), StorageError> {
        let mut connection = connect(&self.database_path)?;
        match breakdown {
            Some(breakdown) => {
                let row = ContextBreakdownRow::from_breakdown(session_id, breakdown)?;
                diesel::insert_into(session_context_breakdowns::table)
                    .values(&row)
                    .on_conflict(session_context_breakdowns::session_id)
                    .do_update()
                    .set(session_context_breakdowns::payload.eq(&row.payload))
                    .execute(&mut connection)
                    .map_err(|error| StorageError::Write {
                        session_id,
                        message: error.to_string(),
                    })?;
            }
            None => {
                diesel::delete(
                    session_context_breakdowns::table
                        .filter(session_context_breakdowns::session_id.eq(session_id.to_string())),
                )
                .execute(&mut connection)
                .map_err(|error| StorageError::Write {
                    session_id,
                    message: error.to_string(),
                })?;
            }
        }
        Ok(())
    }
}

fn load_sessions(repository: StorageRepository) -> Result<RestoredSessions, StorageError> {
    let mut connection = connect(&repository.database_path)?;
    let rows = sessions::table
        .select(SessionRow::as_select())
        .load::<SessionRow>(&mut connection)
        .map_err(|error| StorageError::Read(error.to_string()))?;
    // Turns contain timing, outcome, and metering, never Transcript content.
    // One ordered query avoids the per-Session query fanout during readiness.
    let turn_rows = turns::table
        .order((turns::session_id.asc(), turns::row_order.asc()))
        .select(TurnRow::as_select())
        .load::<TurnRow>(&mut connection)
        .map_err(|error| StorageError::Read(error.to_string()))?;
    let mut links = issue_tables::every_sessions_links(&mut connection)?;
    let mut pull_requests = pull_request_link_table::read_links(&mut connection, None)?;
    let mut watches = pull_request_watch_table::read_watches(&mut connection, None)?;
    let decode_started = std::time::Instant::now();
    let mut by_session: HashMap<String, Vec<TurnRow>> = HashMap::new();
    for turn in turn_rows {
        by_session
            .entry(turn.session_id.clone())
            .or_default()
            .push(turn);
    }
    let mut restored = RestoredSessions {
        forge_pins: forge_pin_table::read_pins(&mut connection)?,
        ..RestoredSessions::default()
    };
    let mut deferred = DeferredSessions {
        repository,
        sessions: HashSet::new(),
        parents: HashMap::new(),
        child_ids: HashSet::new(),
    };
    for row in rows {
        let unreadable = row.unreadable_session()?;
        if row.is_child() {
            deferred.child_ids.insert(unreadable.summary.id);
        }
        // Keep malformed parent metadata inside the per-Session decode
        // boundary below; an invalid link must never fail server startup.
        let parent = row.parent_id().ok().flatten();
        deferred.parents.insert(unreadable.summary.id, parent);
        let turns = by_session.remove(&row.id).unwrap_or_default();
        let linked_issues = links.remove(&row.id).unwrap_or_default();
        let linked = pull_requests.remove(&row.id).unwrap_or_default();
        let server_watches = watches.remove(&row.id).unwrap_or_default();
        let brokered = row.brokered();
        let moved_from = row.moved_from();
        let heard_peers = row.heard_peers();
        let issue_context = row.issue_context();
        let pull_request_context = row.pull_request_context();
        let result = (|| {
            let heard_peers = heard_peers?;
            let (mut summary, revision) = row.into_summary_and_revision()?;
            let turns = turns
                .into_iter()
                .map(TurnRow::into_turn)
                .collect::<Result<Vec<_>, _>>()?;
            summary.standing_inputs.latest_turn =
                crate::protocol::SessionStandingInputs::from_turns(&turns).latest_turn;
            summary.linked_issues.clone_from(&linked_issues);
            summary.linked_pull_requests = linked;
            let snapshot = SessionSnapshot {
                linked_issues,
                linked_pull_requests: summary.linked_pull_requests.clone(),
                title: summary.title.clone(),
                title_pending: false,
                icon: summary.icon.clone(),
                session: summary.session.clone(),
                revision,
                turns,
                prompts: Vec::new(),
                messages: Vec::new(),
                activities: Vec::new(),
                transcript: Vec::new(),
                subagent_interventions: Vec::new(),
                pending_approvals: Vec::new(),
                submitting_approvals: Vec::new(),
                pending_approvals_revision: crate::protocol::SessionRevision(0),
                watches: Vec::new(),
                waiting_on_subagents: None,
                running_subagents: 0,
                current_model: None,
                subagent_usage: None,
                total_cost: None,
                own_cost: None,
                attachments: Vec::new(),
                queued_delegations: 0,
            };
            summary.total_usage = snapshot.total_usage();
            Ok::<_, StorageError>(PersistedSession {
                summary,
                snapshot,
                resume_states: HashMap::new(),
                subagent_identity: None,
                brokered,
                moved_from,
                heard_peers,
                issue_context,
                pull_request_context,
                server_watches,
            })
        })();
        match result {
            Ok(session) => {
                deferred.sessions.insert(unreadable.summary.id);
                restored.readable.push(session);
            }
            Err(error @ StorageError::InvalidSession { .. }) => {
                tracing::warn!(%error, "listing persisted Session as unreadable");
                restored.unreadable.push(unreadable);
            }
            Err(error) => return Err(error),
        }
    }
    restored.deferred = Some(deferred);
    tracing::debug!(
        storage_decode_us = decode_started.elapsed().as_micros() as u64,
        "Session metadata decoded"
    );
    Ok(restored)
}

fn load_session(
    connection: &mut SqliteConnection,
    row: SessionRow,
) -> Result<PersistedSession, StorageError> {
    let stored_session_id = row.id.clone();
    let brokered = row.brokered();
    let moved_from = row.moved_from();
    let heard_peers = row.heard_peers()?;
    let issue_context = row.issue_context();
    let pull_request_context = row.pull_request_context();
    let (mut summary, revision) = row.into_summary_and_revision()?;
    let prompt_rows = prompts::table
        .filter(prompts::session_id.eq(&stored_session_id))
        .order(prompts::row_order.asc())
        .select(PromptRow::as_select())
        .load(connection)
        .map_err(|error| StorageError::Read(error.to_string()))?;
    let turn_rows = turns::table
        .filter(turns::session_id.eq(&stored_session_id))
        .order(turns::row_order.asc())
        .select(TurnRow::as_select())
        .load(connection)
        .map_err(|error| StorageError::Read(error.to_string()))?;
    let message_rows = messages::table
        .filter(messages::session_id.eq(&stored_session_id))
        .order(messages::row_order.asc())
        .select(MessageRow::as_select())
        .load(connection)
        .map_err(|error| StorageError::Read(error.to_string()))?;
    let activity_rows = activities::table
        .filter(activities::session_id.eq(&stored_session_id))
        .order(activities::row_order.asc())
        .select(ActivityRow::as_select())
        .load(connection)
        .map_err(|error| StorageError::Read(error.to_string()))?;
    let resume_state_rows = provider_resume_states::table
        .filter(provider_resume_states::session_id.eq(&stored_session_id))
        .select(ProviderResumeStateRow::as_select())
        .load::<ProviderResumeStateRow>(connection)
        .map_err(|error| StorageError::Read(error.to_string()))?;
    let subagent_identity_row = provider_subagent_identities::table
        .filter(provider_subagent_identities::session_id.eq(&stored_session_id))
        .select(ProviderSubagentIdentityRow::as_select())
        .first::<ProviderSubagentIdentityRow>(connection)
        .optional()
        .map_err(|error| StorageError::Read(error.to_string()))?;

    let decode_started = std::time::Instant::now();
    let prompts = prompt_rows
        .into_iter()
        .map(PromptRow::into_prompt)
        .collect::<Result<Vec<_>, _>>()?;
    let turns = turn_rows
        .into_iter()
        .map(TurnRow::into_turn)
        .collect::<Result<Vec<_>, _>>()?;
    let decoded_messages = message_rows
        .into_iter()
        .map(MessageRow::into_message)
        .collect::<Result<Vec<_>, _>>()?;
    let decoded_activities = activity_rows
        .into_iter()
        .map(ActivityRow::into_activity)
        .collect::<Result<Vec<_>, _>>()?;
    let resume_states = resume_state_rows
        .into_iter()
        .map(ProviderResumeStateRow::into_resume_state)
        .collect::<Result<HashMap<_, _>, StorageError>>()?;
    let mut transcript = decoded_messages
        .iter()
        .map(|(message, order)| {
            (
                *order,
                TranscriptItem::Message {
                    message_id: message.id,
                },
            )
        })
        .chain(decoded_activities.iter().map(|(activity, order)| {
            (
                *order,
                TranscriptItem::Activity {
                    activity_id: activity.id(),
                },
            )
        }))
        .collect::<Vec<_>>();
    transcript.sort_unstable_by_key(|(order, _)| *order);
    // What each bound Attachment was uploaded as, and never its bytes, which
    // only a Provider delivery or a client's fetch reads, by id.
    let bound = prompts
        .iter()
        .flat_map(|prompt| &prompt.attachments)
        .chain(
            decoded_messages
                .iter()
                .flat_map(|(message, _)| &message.attachments),
        )
        .map(|binding| binding.attachment_id.as_str().to_owned())
        .collect::<std::collections::BTreeSet<_>>();
    let attachments = if bound.is_empty() {
        Vec::new()
    } else {
        attachment_table::stored_descriptors(connection, &bound)
            .map_err(|error| StorageError::Read(error.to_string()))?
    };
    summary.linked_pull_requests =
        pull_request_link_table::read_links(connection, Some(&stored_session_id))?
            .remove(&stored_session_id)
            .unwrap_or_default();
    let snapshot = SessionSnapshot {
        linked_issues: issue_tables::links_of(connection, &stored_session_id)?,
        linked_pull_requests: summary.linked_pull_requests.clone(),
        title: summary.title.clone(),
        title_pending: false,
        icon: summary.icon.clone(),
        session: summary.session.clone(),
        revision,
        prompts,
        turns,
        messages: decoded_messages
            .into_iter()
            .map(|(message, _)| message)
            .collect(),
        activities: decoded_activities
            .into_iter()
            .map(|(activity, _)| activity)
            .collect(),
        transcript: transcript.into_iter().map(|(_, item)| item).collect(),
        // A child's Usage lives in the child's own stored Turns, so the
        // roll-up is re-derived across the subtree once every Session is
        // loaded rather than stored twice.
        subagent_interventions: Vec::new(),
        pending_approvals: Vec::new(),
        submitting_approvals: Vec::new(),
        pending_approvals_revision: crate::protocol::SessionRevision(0),
        watches: Vec::new(),
        waiting_on_subagents: None,
        running_subagents: 0,
        current_model: None,
        subagent_usage: None,
        total_cost: None,
        own_cost: None,
        attachments,
        queued_delegations: 0,
    };
    summary.linked_issues.clone_from(&snapshot.linked_issues);
    // Working is reconstructed across the complete Session tree after every
    // stored Session has been loaded; one row cannot see that subtree here.
    summary.standing_inputs.latest_turn =
        crate::protocol::SessionStandingInputs::from_turns(&snapshot.turns).latest_turn;
    summary.total_usage = snapshot.total_usage();
    tracing::debug!(
        storage_decode_us = decode_started.elapsed().as_micros() as u64,
        "Session history decoded"
    );
    Ok(PersistedSession {
        summary,
        snapshot,
        resume_states,
        subagent_identity: subagent_identity_row.map(ProviderSubagentIdentityRow::into_identity),
        brokered,
        moved_from,
        heard_peers,
        issue_context,
        pull_request_context,
        server_watches: pull_request_watch_table::read_watches(
            connection,
            Some(&stored_session_id),
        )?
        .remove(&stored_session_id)
        .unwrap_or_default(),
    })
}

/// One Session's save, encoded where the Session's history is held and
/// handed to the writer to land: the rows storage lacks of it. It owns what
/// it encoded, so nothing of the Session is borrowed, or held, while storage
/// takes it.
pub(crate) struct SessionSave {
    rows: StoredRows,
    /// Set once storage has taken the save.
    landed: SaveLanded,
}

impl SessionSave {
    pub(crate) fn session_id(&self) -> SessionId {
        self.rows.session_id
    }

    /// What the Session it was taken from reads to learn it has landed.
    pub(crate) fn landed(&self) -> SaveLanded {
        self.landed.clone()
    }

    /// The File Changes whose diffs the save writes.
    pub(crate) fn file_change_diffs_written(&self) -> &[crate::protocol::ActivityId] {
        &self.rows.file_diff_activities
    }

    /// Whether the save writes its Session whole.
    fn is_whole(&self) -> bool {
        self.rows.whole
    }
}

/// How one Session's save went.
enum Landing {
    /// It landed.
    Landed,
    /// Storage does not hold what was last saved of the Session.
    OutOfStep(String),
    Refused(StorageError),
}

/// Why a Session's save did not land.
enum SaveRefusal {
    /// Storage does not hold what was last saved of the Session.
    OutOfStep(String),
    Refused(StorageError),
}

/// Writes `rows` in one transaction.
fn save_rows(connection: &mut SqliteConnection, rows: &StoredRows) -> Result<(), SaveRefusal> {
    let session_id = rows.session_id;
    let session = rows.session.id.as_str();
    // Where a save that builds on what storage holds finds it holding
    // something else, which a save of the Session whole puts right.
    let mut out_of_step = None;
    let saved = in_transaction(connection, |connection| {
        diesel::insert_into(sessions::table)
            .values(&rows.session)
            .on_conflict(sessions::id)
            .do_update()
            .set(&rows.session)
            .execute(connection)?;
        if let Some(links) = &rows.linked_issues {
            issue_tables::write_links(connection, session, links)?;
        }
        if let Some(links) = &rows.linked_pull_requests {
            pull_request_link_table::write_links(connection, session, links)?;
        }
        if rows.whole {
            diesel::delete(prompts::table.filter(prompts::session_id.eq(session)))
                .execute(connection)?;
            diesel::delete(turns::table.filter(turns::session_id.eq(session)))
                .execute(connection)?;
            diesel::delete(messages::table.filter(messages::session_id.eq(session)))
                .execute(connection)?;
            diesel::delete(activities::table.filter(activities::session_id.eq(session)))
                .execute(connection)?;
        }
        // A row storage already holds is one it was never meant to.
        let mut inserted = |result: QueryResult<usize>, kind: &str| {
            result.map_err(|error| {
                if let diesel::result::Error::DatabaseError(
                    diesel::result::DatabaseErrorKind::UniqueViolation,
                    _,
                ) = &error
                {
                    out_of_step = Some(format!("storage already holds a {kind} row: {error}"));
                }
                error
            })
        };
        if !rows.prompts.is_empty() {
            inserted(
                diesel::insert_into(prompts::table)
                    .values(&rows.prompts)
                    .execute(connection),
                "Prompt",
            )?;
        }
        if !rows.turns.is_empty() {
            inserted(
                diesel::insert_into(turns::table)
                    .values(&rows.turns)
                    .execute(connection),
                "Turn",
            )?;
        }
        if !rows.messages.is_empty() {
            inserted(
                diesel::insert_into(messages::table)
                    .values(&rows.messages)
                    .execute(connection),
                "Message",
            )?;
        }
        if !rows.activities.is_empty() {
            inserted(
                diesel::insert_into(activities::table)
                    .values(&rows.activities)
                    .execute(connection),
                "Activity",
            )?;
        }
        // A moved row storage holds none of is one it lost.
        let mut updated =
            |result: QueryResult<usize>, kind: &str, moved: &MovedPayload| match result? {
                1 => Ok(()),
                _ => {
                    out_of_step = Some(format!("storage holds no {kind} row {}", moved.id));
                    Err(diesel::result::Error::NotFound)
                }
            };
        for moved in &rows.moved.prompts {
            updated(
                diesel::update(prompts::table.find(&moved.id))
                    .set(prompts::payload.eq(&moved.payload))
                    .execute(connection),
                "Prompt",
                moved,
            )?;
        }
        for moved in &rows.moved.turns {
            updated(
                diesel::update(turns::table.find(&moved.id))
                    .set(turns::payload.eq(&moved.payload))
                    .execute(connection),
                "Turn",
                moved,
            )?;
        }
        for moved in &rows.moved.messages {
            updated(
                diesel::update(messages::table.find(&moved.id))
                    .set(messages::payload.eq(&moved.payload))
                    .execute(connection),
                "Message",
                moved,
            )?;
        }
        for moved in &rows.moved.activities {
            updated(
                diesel::update(activities::table.find(&moved.id))
                    .set(activities::payload.eq(&moved.payload))
                    .execute(connection),
                "Activity",
                moved,
            )?;
        }
        // A File Change's diffs are written whole each time they are
        // replaced, so a row storage holds is written again in place. A save
        // of the Session whole writes only those its process recorded, and
        // leaves those recorded before, which nothing of it holds.
        for diffs in &rows.file_diffs {
            diesel::insert_into(file_change_diffs::table)
                .values(diffs)
                .on_conflict(file_change_diffs::activity_id)
                .do_update()
                .set(file_change_diffs::payload.eq(diffs.payload()))
                .execute(connection)?;
        }
        attachment_table::join_session_attachments(connection, session, &rows.attachment_ids)?;
        if let Some(identity) = &rows.subagent_identity {
            diesel::insert_into(provider_subagent_identities::table)
                .values(identity)
                .on_conflict(provider_subagent_identities::session_id)
                .do_update()
                .set(identity)
                .execute(connection)?;
        }
        Ok(())
    });
    saved.map_err(|message| match out_of_step {
        Some(found) if !rows.whole => SaveRefusal::OutOfStep(found),
        _ => SaveRefusal::Refused(StorageError::Write {
            session_id,
            message,
        }),
    })
}

/// Runs `work` in one transaction, answering with what `work` itself failed
/// by. SQLite ends a transaction itself where a statement finds the disk full
/// or cannot be written, and Diesel then answers only that its own rollback
/// found no transaction to end, which names nothing anyone can act on.
///
/// It holds the database's one place to write from its beginning, waiting for
/// it as long as any write does. Taken only at its first write, after it had
/// read, it would be refused outright wherever another connection — a remote
/// Subagent's record, an upload — landed anything in between: SQLite lets
/// nothing write over what it read before that, and no wait mends it.
fn in_transaction<T>(
    connection: &mut SqliteConnection,
    work: impl FnOnce(&mut SqliteConnection) -> QueryResult<T>,
) -> Result<T, String> {
    let mut refused = None;
    connection
        .immediate_transaction(|connection| {
            work(connection).inspect_err(|error| refused = Some(error.to_string()))
        })
        .map_err(|error: diesel::result::Error| refused.unwrap_or_else(|| error.to_string()))
}

fn initialize_database(database_path: &Path) -> Result<(), StorageError> {
    if try_seed_from_test_template(database_path)? {
        return protect_current_user_file(database_path).map_err(|error| StorageError::Open {
            path: database_path.to_owned(),
            message: error.to_string(),
        });
    }
    let mut connection = connect(database_path)?;
    refuse_newer_schema(&mut connection)?;
    connection
        .run_pending_migrations(MIGRATIONS)
        .map_err(|error| StorageError::Migration(error.to_string()))?;
    protect_current_user_file(database_path).map_err(|error| StorageError::Open {
        path: database_path.to_owned(),
        message: error.to_string(),
    })
}

/// In test runs (`sqlite_synchronous_mode() == "OFF"`), seeds a brand-new SQLite database by
/// copying a once-migrated empty schema template instead of running all 41 Diesel DDL migrations
/// from scratch on every test Server startup. Returns `Ok(true)` when seeded from the template,
/// or `Ok(false)` to fall back to ordinary creation and migration (existing DBs, `:memory:`, or
/// unwritable parent directories whose error path must behave identically).
fn try_seed_from_test_template(database_path: &Path) -> Result<bool, StorageError> {
    if sqlite_synchronous_mode() != "OFF" {
        return Ok(false);
    }
    if database_path.exists() || database_path.to_str() == Some(":memory:") {
        return Ok(false);
    }
    if !database_path
        .parent()
        .is_some_and(|parent| !parent.as_os_str().is_empty() && parent.is_dir())
    {
        return Ok(false);
    }
    let Some(template) = test_schema_template_path() else {
        return Ok(false);
    };
    if !template.is_file() {
        static PARTIAL_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let seq = PARTIAL_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let partial = template.with_extension(format!("tmp.{}.{seq}", std::process::id()));
        let built = (|| -> Result<(), StorageError> {
            let mut connection = connect(&partial)?;
            connection
                .run_pending_migrations(MIGRATIONS)
                .map_err(|error| StorageError::Migration(error.to_string()))?;
            // Dropping the sole connection cleanly checkpoints the WAL into the main DB file.
            drop(connection);
            Ok(())
        })();
        if built.is_err() {
            let _ = std::fs::remove_file(&partial);
            let _ = std::fs::remove_file(format!("{}-wal", partial.display()));
            let _ = std::fs::remove_file(format!("{}-shm", partial.display()));
            return Ok(false);
        }
        if std::fs::rename(&partial, &template).is_err() {
            let _ = std::fs::remove_file(&partial);
        }
        let _ = std::fs::remove_file(format!("{}-wal", partial.display()));
        let _ = std::fs::remove_file(format!("{}-shm", partial.display()));
    }
    if !template.is_file() {
        return Ok(false);
    }
    Ok(std::fs::copy(&template, database_path).is_ok())
}

fn test_schema_template_path() -> Option<PathBuf> {
    static PATH: std::sync::OnceLock<Option<PathBuf>> = std::sync::OnceLock::new();
    PATH.get_or_init(|| {
        // Key by schema version and current executable metadata (size + mtime) so any rebuild or
        // migration edit invalidates the cached template without reading or hashing the binary.
        let exe = std::env::current_exe().ok()?;
        let metadata = std::fs::metadata(&exe).ok()?;
        let modified = metadata
            .modified()
            .ok()
            .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0, |duration| duration.as_nanos());
        let key = format!(
            "{CURRENT_SCHEMA_VERSION}:{}:{}:{modified}",
            exe.display(),
            metadata.len()
        );
        let hash = blake3::hash(key.as_bytes());
        let short = &hash.to_hex()[..16];
        Some(std::env::temp_dir().join(format!(
            "shaman-test-schema-{CURRENT_SCHEMA_VERSION}-{short}.db"
        )))
    })
    .clone()
}

fn connect(database_path: &Path) -> Result<SqliteConnection, StorageError> {
    connect_with_busy_timeout(database_path, std::time::Duration::from_secs(5))
}

fn sqlite_synchronous_mode() -> &'static str {
    if cfg!(test) {
        return "OFF";
    }
    #[cfg(not(shaman_release_build))]
    {
        static FAST_TEST_SYNC: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if *FAST_TEST_SYNC.get_or_init(|| {
            std::env::var_os("NEXTEST").is_some()
                || std::env::var_os("SHAMAN_TEST_SQLITE_SYNCHRONOUS_OFF").is_some()
        }) {
            return "OFF";
        }
    }
    // In WAL mode, NORMAL is SQLite's recommended setting: durable across process crashes and
    // corruption-safe on power loss without an fsync on every transaction commit.
    "NORMAL"
}

fn connect_with_busy_timeout(
    database_path: &Path,
    busy_timeout: std::time::Duration,
) -> Result<SqliteConnection, StorageError> {
    let database_url = database_path
        .to_str()
        .ok_or_else(|| StorageError::InvalidDatabasePath(database_path.to_owned()))?;
    let mut connection =
        SqliteConnection::establish(database_url).map_err(|error| StorageError::Open {
            path: database_path.to_owned(),
            message: error.to_string(),
        })?;
    connection.set_instrumentation(|event: diesel::connection::InstrumentationEvent<'_>| {
        if matches!(
            event,
            diesel::connection::InstrumentationEvent::StartQuery { .. }
        ) {
            tracing::debug!(storage_query = 1_u64, "Session repository query");
        }
    });
    // Journal-mode setup itself can encounter a concurrent writer, so install
    // the busy handler before any operation that needs a database lock.
    connection
        .batch_execute(&format!(
            "PRAGMA busy_timeout = {}; PRAGMA journal_mode = WAL; PRAGMA synchronous = {}; PRAGMA foreign_keys = ON;",
            busy_timeout.as_millis(),
            sqlite_synchronous_mode()
        ))
        .map_err(|error| StorageError::Open {
            path: database_path.to_owned(),
            message: error.to_string(),
        })?;
    Ok(connection)
}

#[derive(QueryableByName)]
struct CountRow {
    #[diesel(sql_type = BigInt)]
    value: i64,
}

#[derive(QueryableByName)]
struct VersionRow {
    #[diesel(sql_type = Text)]
    version: String,
}

fn refuse_newer_schema(connection: &mut SqliteConnection) -> Result<(), StorageError> {
    let migration_table = diesel::sql_query(
        "SELECT COUNT(*) AS value FROM sqlite_master WHERE type = 'table' AND name = '__diesel_schema_migrations'",
    )
    .get_result::<CountRow>(connection)
    .map_err(|error| StorageError::Read(error.to_string()))?;
    if migration_table.value == 0 {
        return Ok(());
    }
    let latest = diesel::sql_query(
        "SELECT version FROM __diesel_schema_migrations ORDER BY version DESC LIMIT 1",
    )
    .get_result::<VersionRow>(connection)
    .optional()
    .map_err(|error| StorageError::Read(error.to_string()))?;
    if let Some(latest) = latest
        && latest.version.as_str() > CURRENT_SCHEMA_VERSION
    {
        return Err(StorageError::NewerSchema {
            database_version: latest.version,
            binary_version: CURRENT_SCHEMA_VERSION,
        });
    }
    Ok(())
}

async fn on_blocking_task<T>(
    operation: &'static str,
    task: impl FnOnce() -> Result<T, StorageError> + Send + 'static,
) -> Result<T, StorageError>
where
    T: Send + 'static,
{
    tokio::task::spawn_blocking(task)
        .await
        .map_err(|error| StorageError::BlockingTask {
            operation,
            message: error.to_string(),
        })?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn connection_setup_honors_busy_timeout_while_database_is_locked() {
        let directory = tempfile::tempdir().expect("create database directory");
        let path = directory.path().join("locked.db");
        let mut owner = SqliteConnection::establish(path.to_str().expect("UTF-8 fixture path"))
            .expect("open lock owner");
        owner
            .batch_execute("CREATE TABLE fixture (id INTEGER); BEGIN EXCLUSIVE;")
            .expect("hold an exclusive database lock");

        let wait = std::time::Duration::from_millis(20);
        let started = std::time::Instant::now();
        let result = connect_with_busy_timeout(&path, wait);
        let elapsed = started.elapsed();
        assert!(
            matches!(result, Err(StorageError::Open { ref message, .. }) if message.contains("locked"))
        );
        assert!(
            elapsed >= wait,
            "connection setup must wait for the configured busy timeout; returned after {elapsed:?}"
        );
        owner
            .batch_execute("ROLLBACK;")
            .expect("release database lock");
        connect_with_busy_timeout(&path, wait).expect("connect after the lock is released");
    }

    /// Work that reads before it writes still lands where another connection
    /// means to write meanwhile: that one waits its turn, rather than land in
    /// between and leave this one's reading behind, which SQLite refuses to
    /// write over however long it might wait.
    #[test]
    fn work_that_reads_before_it_writes_is_not_overtaken() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("overtaken.db");
        let mut connection = connect(&path).unwrap();
        connection
            .batch_execute("CREATE TABLE fixture (id INTEGER); INSERT INTO fixture VALUES (1);")
            .unwrap();
        let mut other = connect_with_busy_timeout(&path, std::time::Duration::ZERO).unwrap();
        let landed = in_transaction(&mut connection, |connection| {
            let read = diesel::sql_query("SELECT COUNT(*) AS value FROM fixture")
                .get_result::<CountRow>(connection)?;
            assert_eq!(read.value, 1);
            let overtaking = other.batch_execute("INSERT INTO fixture VALUES (2);");
            let deleted = diesel::sql_query("DELETE FROM fixture").execute(connection)?;
            assert!(overtaking.is_err(), "it was let in between");
            Ok(deleted)
        });
        assert_eq!(landed, Ok(1));
        other
            .batch_execute("INSERT INTO fixture VALUES (2);")
            .expect("its turn comes");
    }

    #[test]
    fn a_transaction_a_full_database_ends_fails_naming_the_full_database() {
        let directory = tempfile::tempdir().expect("create database directory");
        let path = directory.path().join("full.db");
        let mut connection = connect(&path).expect("open the database");
        connection
            .batch_execute("CREATE TABLE fixture (body BLOB); PRAGMA max_page_count = 16;")
            .expect("leave the database no room to grow");

        let refused = in_transaction(&mut connection, |connection| {
            diesel::sql_query("INSERT INTO fixture (body) VALUES (randomblob(1000000))")
                .execute(connection)
        })
        .expect_err("the database has no room for the row");

        assert_eq!(refused, "database or disk is full");
    }
}
