//! The persistence DTO layer: the row shape of each stored table, and its conversions to and from
//! the domain types in [`crate::protocol`].
//!
//! Nothing here touches a connection. Each row type owns both directions of its own mapping —
//! `from_*` on the way down, `into_*` on the way back — along with the encoding helpers those
//! conversions share, leaving the storage root to connections, migrations, and queries.

use std::{
    borrow::Cow,
    collections::HashMap,
    fmt,
    path::{Path, PathBuf},
};

use diesel::prelude::*;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use uuid::Uuid;

use crate::{
    model_catalog::RememberedProviderCatalog,
    protocol::{
        Activity, ActivityId, ActivityStatus, AgentId, AgentIdentity, AgentSelection,
        AttachmentBinding, Author, ContextBreakdown, Cost, CostBasis, FileChange, FileChangeDiffs,
        Message, MessageId, MessageRole, MessageStatus, ModelDescriptor, ModelId,
        ModelOptionChoiceId, ModelOptionId, ModelOptionSelection, ModelOptionValue, Prompt,
        PromptCache, PromptDelivery, PromptId, PromptOrder, PromptStatus, PromptWithdrawal,
        ProviderId, Session, SessionId, SessionRevision, SessionSnapshot, SessionStandingInputs,
        SessionSummary, SessionTimestamp, SkillId, SkillInvocation, TextSpan, TranscriptItem, Turn,
        TurnId, TurnStatus, UnreadableSessionSummary, Usage, Workspace, WorkspaceDescription,
        WorkspaceId,
    },
    provider::{ProviderResumeState, ProviderSubagentId},
};

use super::{
    StorageError, StoredResumeState, StoredSubagentIdentity, StoredWorkspace,
    UnreadableStoredSession, WorkspacePresentation, WorkspaceProvenance, activities,
    file_change_diffs, landing_agent_selection, messages, model_catalog, onboarded, prompts,
    provider_resume_states, provider_subagent_identities, session_context_breakdowns, sessions,
    turns,
    unsaved::{SessionRows, UnsavedRows},
    workspaces,
};

/// One Provider's remembered Model Catalog: the Models and warning it last
/// served, as one JSON payload, beside when it served them.
#[derive(AsChangeset, Insertable, Queryable, Selectable)]
#[diesel(table_name = model_catalog)]
pub(super) struct ModelCatalogRow {
    provider: String,
    payload: String,
    discovered_at: i64,
}

#[derive(Deserialize, Serialize)]
struct ModelCatalogPayload {
    models: Vec<ModelDescriptor>,
    warning: Option<String>,
}

impl ModelCatalogRow {
    pub(super) fn from_remembered(
        remembered: RememberedProviderCatalog,
    ) -> Result<Self, StorageError> {
        Ok(Self {
            provider: remembered.provider.to_string(),
            payload: serde_json::to_string(&ModelCatalogPayload {
                models: remembered.models,
                warning: remembered.warning,
            })
            .map_err(|error| StorageError::WriteModelCatalog(error.to_string()))?,
            discovered_at: i64::try_from(remembered.discovered_at.0).unwrap_or(i64::MAX),
        })
    }

    /// Nothing for a payload this binary cannot read: a remembered catalog is
    /// best-effort, and the Provider is asked again on the next connect.
    pub(super) fn into_remembered(self) -> Option<RememberedProviderCatalog> {
        let payload: ModelCatalogPayload = serde_json::from_str(&self.payload).ok()?;
        Some(RememberedProviderCatalog {
            provider: ProviderId::new(self.provider),
            models: payload.models,
            warning: payload.warning,
            discovered_at: SessionTimestamp(u64::try_from(self.discovered_at).unwrap_or(0)),
        })
    }
}

#[derive(AsChangeset, Insertable, Queryable, Selectable)]
#[diesel(table_name = landing_agent_selection)]
pub(super) struct LandingAgentSelectionRow {
    singleton: i32,
    selection: String,
}

impl LandingAgentSelectionRow {
    pub(super) fn from_selection(selection: AgentSelection) -> Result<Self, StorageError> {
        Ok(Self {
            singleton: 1,
            selection: serde_json::to_string(&selection)
                .map_err(|error| StorageError::WriteLandingAgentSelection(error.to_string()))?,
        })
    }

    pub(super) fn into_selection(self) -> Option<AgentSelection> {
        serde_json::from_str(&self.selection).ok()
    }
}

/// That this Server has been onboarded, and when, as one JSON record.
#[derive(AsChangeset, Insertable, Queryable, Selectable)]
#[diesel(table_name = onboarded)]
pub(super) struct OnboardedRow {
    singleton: i32,
    record: String,
}

/// What the `onboarded` row records: when a Client first took this Server's
/// Onboarding.
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct OnboardedRecord {
    onboarded_at: SessionTimestamp,
}

impl OnboardedRow {
    pub(super) fn onboarded_at(at: SessionTimestamp) -> Result<Self, StorageError> {
        Ok(Self {
            singleton: 1,
            record: serde_json::to_string(&OnboardedRecord { onboarded_at: at })
                .map_err(|error| StorageError::WriteOnboarded(error.to_string()))?,
        })
    }

    pub(super) fn into_record(self) -> Option<OnboardedRecord> {
        serde_json::from_str(&self.record).ok()
    }
}

/// One entry of the Workspace Registry: a Workspace's presented root and how
/// that presents it, its Icon and its Description, and how it came to be
/// known, each way of saying how as JSON.
/// `created_at` stamps the row's first write, whichever made it; each later
/// write of the Icon or the Description moves `updated_at` alone, through the
/// explicit conflict updates in `StorageRepository` rather than through this
/// row's own `Insertable` derive, and no later write moves its provenance.
#[derive(Insertable, Queryable, Selectable)]
#[diesel(table_name = workspaces)]
pub(super) struct WorkspaceRow {
    id: String,
    icon: Option<String>,
    created_at: i64,
    updated_at: i64,
    description: Option<String>,
    description_set: bool,
    path: Option<String>,
    provenance: String,
    presentation: Option<String>,
}

impl WorkspaceRow {
    /// An entry made by its first sighting, presented at `path` where a
    /// column can spell it, as `presentation` says it is, and carrying
    /// nothing yet.
    pub(super) fn entered(
        workspace_id: WorkspaceId,
        path: Option<String>,
        presentation: Option<WorkspacePresentation>,
        provenance: &WorkspaceProvenance,
        at: SessionTimestamp,
    ) -> Self {
        let stamp = i64::try_from(at.0).unwrap_or(i64::MAX);
        Self {
            id: workspace_id.0,
            icon: None,
            created_at: stamp,
            updated_at: stamp,
            description: None,
            description_set: false,
            path,
            provenance: json_column(provenance),
            presentation: presentation.as_ref().map(json_column),
        }
    }

    pub(super) fn from_icon(
        workspace_id: WorkspaceId,
        icon: String,
        provenance: &WorkspaceProvenance,
        at: SessionTimestamp,
    ) -> Self {
        Self {
            icon: Some(icon),
            ..Self::entered(workspace_id, None, None, provenance, at)
        }
    }

    pub(super) fn from_description(
        workspace_id: WorkspaceId,
        description: Option<WorkspaceDescription>,
        provenance: &WorkspaceProvenance,
        at: SessionTimestamp,
    ) -> Self {
        let (description, description_set) = description.map_or((None, false), |description| {
            (Some(description.text), description.set)
        });
        Self {
            description,
            description_set,
            ..Self::entered(workspace_id, None, None, provenance, at)
        }
    }

    /// The entry as the Session store holds it, or `None` where its
    /// provenance no longer reads; a presentation that no longer reads is
    /// one not known. A Description is only ever set with text, so a row
    /// whose text is absent carries none, whatever its flag says.
    pub(super) fn into_stored(self) -> Option<(WorkspaceId, StoredWorkspace)> {
        let provenance = match serde_json::from_str(&self.provenance) {
            Ok(provenance) => provenance,
            Err(error) => {
                tracing::warn!(
                    workspace_id = %self.id,
                    "a Workspace Registry entry's provenance no longer reads: {error}"
                );
                return None;
            }
        };
        let description = self.description.map(|text| WorkspaceDescription {
            text,
            set: self.description_set,
        });
        let presentation = self
            .presentation
            .and_then(|presentation| serde_json::from_str(&presentation).ok());
        Some((
            WorkspaceId(self.id),
            StoredWorkspace {
                icon: self.icon,
                description,
                path: self.path.map(PathBuf::from),
                presentation,
                provenance,
            },
        ))
    }
}

/// How a Registry entry says how — how it came to be known, or how its path
/// presents it — as its column spells it.
pub(super) fn json_column(value: &impl Serialize) -> String {
    serde_json::to_string(value).expect("a Registry entry's facts always serialize")
}

#[derive(AsChangeset, Insertable, Queryable, Selectable)]
#[diesel(table_name = sessions, treat_none_as_null = true)]
pub(super) struct SessionRow {
    pub(super) id: String,
    title: String,
    icon: Option<String>,
    settled_at: Option<i64>,
    viewed_at: Option<i64>,
    created_at: i64,
    updated_at: i64,
    workspace: String,
    agent_selection: Option<String>,
    agent_selection_availability: String,
    status: String,
    revision: i64,
    parent_session_id: Option<String>,
    context_fill: Option<String>,
    brokered: bool,
    remote_parent: Option<String>,
    prompt_cache: Option<String>,
    heard_peers: Option<String>,
    issue_context: Option<String>,
    pull_request_context: Option<String>,
}

#[derive(Insertable, Queryable, Selectable)]
#[diesel(table_name = prompts)]
pub(super) struct PromptRow {
    id: String,
    session_id: String,
    row_order: i64,
    admission_order: i64,
    payload: String,
}

#[derive(Insertable, Queryable, Selectable)]
#[diesel(table_name = turns)]
pub(super) struct TurnRow {
    id: String,
    pub(super) session_id: String,
    prompt_id: Option<String>,
    row_order: i64,
    payload: String,
}

#[derive(Insertable, Queryable, Selectable)]
#[diesel(table_name = messages)]
pub(super) struct MessageRow {
    id: String,
    session_id: String,
    turn_id: String,
    row_order: i64,
    transcript_order: i64,
    payload: String,
}

#[derive(Insertable, Queryable, Selectable)]
#[diesel(table_name = activities)]
pub(super) struct ActivityRow {
    id: String,
    session_id: String,
    /// Absent for a Move, which belongs to no Turn.
    turn_id: Option<String>,
    row_order: i64,
    transcript_order: i64,
    payload: String,
}

/// The diffs one File Change keeps, as the JSON its route answers them in
/// (ADR-0085).
#[derive(Insertable, Queryable, Selectable)]
#[diesel(table_name = file_change_diffs)]
pub(super) struct FileChangeDiffsRow {
    activity_id: String,
    session_id: String,
    payload: String,
}

impl FileChangeDiffsRow {
    fn of(
        session_id: SessionId,
        activity_id: ActivityId,
        diffs: &FileChangeDiffs,
    ) -> Result<Self, StorageError> {
        Ok(Self {
            activity_id: activity_id.to_string(),
            session_id: session_id.to_string(),
            payload: encode(session_id, "File Change diffs", diffs)?,
        })
    }

    pub(super) fn payload(&self) -> &str {
        &self.payload
    }

    pub(super) fn into_diffs(self) -> Result<FileChangeDiffs, StorageError> {
        decode(&self.session_id, "File Change diffs", &self.payload)
    }
}

#[derive(Insertable, Queryable, Selectable)]
#[diesel(table_name = session_context_breakdowns)]
pub(super) struct ContextBreakdownRow {
    session_id: String,
    pub(super) payload: String,
}

impl ContextBreakdownRow {
    pub(super) fn from_breakdown(
        session_id: SessionId,
        breakdown: &ContextBreakdown,
    ) -> Result<Self, StorageError> {
        let mut stored = breakdown.clone();
        stored.recorded = false;
        Ok(Self {
            session_id: session_id.to_string(),
            payload: encode(session_id, "Context Breakdown", &stored)?,
        })
    }

    /// Nothing for a payload this binary cannot read: a recorded Context
    /// Breakdown is best-effort, and the Provider measures again on the next
    /// Turn.
    pub(super) fn into_breakdown(self) -> Option<ContextBreakdown> {
        let mut breakdown: ContextBreakdown = serde_json::from_str(&self.payload).ok()?;
        breakdown.recorded = false;
        Some(breakdown)
    }
}

#[derive(Insertable, Queryable, Selectable)]
#[diesel(table_name = provider_resume_states)]
pub(super) struct ProviderResumeStateRow {
    session_id: String,
    provider: String,
    pub(super) payload: String,
}

impl ProviderResumeStateRow {
    pub(super) fn from_resume_state(state: &StoredResumeState) -> Result<Self, StorageError> {
        Ok(Self {
            session_id: state.session_id.to_string(),
            provider: state.provider.to_string(),
            payload: encode(
                state.session_id,
                "Resume State",
                state.resume_state.payload(),
            )?,
        })
    }

    pub(super) fn into_resume_state(
        self,
    ) -> Result<(ProviderId, ProviderResumeState), StorageError> {
        let payload = decode::<serde_json::Value>(&self.session_id, "Resume State", &self.payload)?;
        Ok((
            ProviderId::new(self.provider),
            ProviderResumeState::new(payload),
        ))
    }
}

/// The Provider's own identity for the Subagent a child Session is, keyed by
/// that Session. Plain columns rather than a payload: the identity is the
/// Provider's opaque string, which Shaman only ever compares.
#[derive(AsChangeset, Insertable, Queryable, Selectable)]
#[diesel(table_name = provider_subagent_identities)]
pub(super) struct ProviderSubagentIdentityRow {
    session_id: String,
    provider: String,
    subagent_id: String,
}

impl ProviderSubagentIdentityRow {
    fn from_identity(session_id: &str, identity: &StoredSubagentIdentity) -> Self {
        Self {
            session_id: session_id.to_owned(),
            provider: identity.provider.to_string(),
            subagent_id: identity.subagent_id.as_str().to_owned(),
        }
    }

    pub(super) fn into_identity(self) -> StoredSubagentIdentity {
        StoredSubagentIdentity {
            provider: ProviderId::new(self.provider),
            subagent_id: ProviderSubagentId::new(self.subagent_id),
        }
    }
}

pub(super) struct StoredRows {
    pub(super) session_id: SessionId,
    /// Whether these are every row of the Session, replacing whatever
    /// storage holds of it, rather than only what storage lacks.
    pub(super) whole: bool,
    pub(super) session: SessionRow,
    /// The rows storage holds none of yet, each inserted.
    pub(super) prompts: Vec<PromptRow>,
    pub(super) turns: Vec<TurnRow>,
    pub(super) messages: Vec<MessageRow>,
    pub(super) activities: Vec<ActivityRow>,
    /// The rows storage holds whose content has moved since, each updated
    /// in place.
    pub(super) moved: MovedPayloads,
    /// Written only with the Session whole: the identity is fixed at the
    /// spawn that creates the Session, and never moves after.
    pub(super) subagent_identity: Option<ProviderSubagentIdentityRow>,
    /// Every Attachment the inserted Prompts and Messages bind, and every
    /// Picture the inserted and moved Messages and Tool Calls keep, once
    /// each. A Prompt or Message binds its Attachments as it is added and
    /// never after, so the rows storage already holds have joined theirs; a
    /// Message keeps its Pictures once it has stopped being written, and a
    /// Tool Call as it completes, each of which moves its row.
    pub(super) attachment_ids: Vec<String>,
    /// Every pull request the Session links and their Watches, replacing
    /// those storage holds of it, where the save writes it whole or they
    /// changed since.
    pub(super) linked_pull_requests: Option<super::pull_request_link_table::LinkAndWatchRows>,
    /// The diffs of each File Change whose diffs were replaced, or of every
    /// one the Session holds where it is written whole, each written in place
    /// of what storage holds of it.
    pub(super) file_diffs: Vec<FileChangeDiffsRow>,
    /// The File Changes whose diffs [`Self::file_diffs`] writes.
    pub(super) file_diff_activities: Vec<ActivityId>,
    /// Every Issue Link the Session holds, replacing those storage holds of
    /// it, where the save writes it whole or its links changed since.
    pub(super) linked_issues: Option<Vec<super::issue_tables::IssueLinkRow>>,
}

/// The payloads of rows storage holds whose content has moved, by table.
/// Nothing else of such a row moves: its identity, its order, and the Turn
/// or Prompt it belongs to are fixed when it is added.
#[derive(Default)]
pub(super) struct MovedPayloads {
    pub(super) prompts: Vec<MovedPayload>,
    pub(super) turns: Vec<MovedPayload>,
    pub(super) messages: Vec<MovedPayload>,
    pub(super) activities: Vec<MovedPayload>,
}

pub(super) struct MovedPayload {
    pub(super) id: String,
    pub(super) payload: String,
}

#[derive(Clone, Copy)]
struct RowPosition<'a> {
    session_id: SessionId,
    stored_session_id: &'a str,
    row_order: usize,
}

impl<'a> RowPosition<'a> {
    fn new(session_id: SessionId, stored_session_id: &'a str, row_order: usize) -> Self {
        Self {
            session_id,
            stored_session_id,
            row_order,
        }
    }
}

#[derive(Clone, Copy)]
struct TranscriptPosition<'a> {
    row: RowPosition<'a>,
    transcript_order: usize,
}

impl StoredRows {
    /// The rows of `session` that `unsaved` says storage lacks — every one,
    /// where the Session is to be written whole — encoded from the Session
    /// where it is held, which is read and never copied.
    pub(super) fn from_session(
        session: &SessionRows<'_>,
        unsaved: &UnsavedRows,
    ) -> Result<Self, StorageError> {
        let SessionRows {
            settled_at,
            viewed_at,
            created_at,
            updated_at,
            snapshot,
            subagent_identity,
            brokered,
            moved_from,
            heard_peers,
            issue_context,
            pull_request_context,
            server_watches,
            file_diffs,
        } = *session;
        let whole = unsaved.is_whole();
        let stored = unsaved.stored_counts();
        let session_id = snapshot.session.id;
        let id = session_id.to_string();
        let mut session = SessionRow::from_parts(
            snapshot,
            settled_at,
            viewed_at,
            created_at,
            updated_at,
            brokered,
            moved_from,
            heard_peers,
        )?;
        session.issue_context = issue_context
            .map(|context| encode(session_id, "issue context", context))
            .transpose()?;
        session.pull_request_context = pull_request_context
            .map(|context| encode(session_id, "pull request context", context))
            .transpose()?;
        let new_prompts = unstored(&snapshot.prompts, stored.prompts);
        let new_turns = unstored(&snapshot.turns, stored.turns);
        let new_messages = unstored(&snapshot.messages, stored.messages);
        let new_activities = unstored(&snapshot.activities, stored.activities);
        // Only a Message or Activity storage lacks has a Transcript place to
        // write, and each was added to the Transcript as it was added to the
        // Session, so its place lies past those storage holds too.
        let transcript_order = snapshot
            .transcript
            .iter()
            .enumerate()
            .skip(stored.transcript)
            .filter_map(|(order, item)| Some((transcript_identity(*item)?, order)))
            .collect::<HashMap<_, _>>();
        // A Message's Pictures are kept once it has stopped being written,
        // so a Message storage already holds joins them as it moves.
        let moved_messages = unsaved
            .messages
            .iter()
            .filter(|_| !whole)
            .filter_map(|index| snapshot.messages.get(*index));
        // A Tool Call's Pictures arrive with its completion, which moves its
        // row, or with the row itself where storage held none of it yet.
        let moved_activities = unsaved
            .activities
            .iter()
            .filter(|_| !whole)
            .filter_map(|index| snapshot.activities.get(*index));
        let tool_call_pictures = new_activities
            .iter()
            .chain(moved_activities)
            .filter_map(|activity| match activity {
                Activity::ToolCall { pictures, .. } => Some(pictures),
                _ => None,
            })
            .flatten()
            .filter_map(|picture| picture.kept_picture());
        let attachment_ids = new_prompts
            .iter()
            .flat_map(|prompt| &prompt.attachments)
            .chain(new_messages.iter().flat_map(|message| &message.attachments))
            .map(|binding| binding.attachment_id.as_str().to_owned())
            .chain(
                new_messages
                    .iter()
                    .chain(moved_messages)
                    .flat_map(|message| &message.pictures)
                    .filter_map(|picture| picture.kept())
                    .chain(tool_call_pictures)
                    .map(|kept| kept.id.as_str().to_owned()),
            )
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect();
        let prompts = new_prompts
            .iter()
            .enumerate()
            .map(|(offset, prompt)| {
                PromptRow::from_prompt(
                    RowPosition::new(session_id, &id, stored.prompts + offset),
                    prompt,
                )
            })
            .collect::<Result<Vec<_>, _>>()?;
        let turns = new_turns
            .iter()
            .enumerate()
            .map(|(offset, turn)| {
                TurnRow::from_turn(
                    RowPosition::new(session_id, &id, stored.turns + offset),
                    turn,
                )
            })
            .collect::<Result<Vec<_>, _>>()?;
        let messages = new_messages
            .iter()
            .enumerate()
            .map(|(offset, message)| {
                let presentation = transcript_order
                    .get(&TranscriptIdentity::Message(message.id))
                    .copied()
                    .ok_or_else(|| invalid_session(&id, "Transcript", "Message is missing"))?;
                MessageRow::from_message(
                    TranscriptPosition {
                        row: RowPosition::new(session_id, &id, stored.messages + offset),
                        transcript_order: presentation,
                    },
                    message,
                )
            })
            .collect::<Result<Vec<_>, _>>()?;
        let activities = new_activities
            .iter()
            .enumerate()
            .map(|(offset, activity)| {
                let presentation = transcript_order
                    .get(&TranscriptIdentity::Activity(activity.id()))
                    .copied()
                    .ok_or_else(|| invalid_session(&id, "Transcript", "Activity is missing"))?;
                ActivityRow::from_activity(
                    TranscriptPosition {
                        row: RowPosition::new(session_id, &id, stored.activities + offset),
                        transcript_order: presentation,
                    },
                    activity,
                )
            })
            .collect::<Result<Vec<_>, _>>()?;
        let moved = if whole {
            MovedPayloads::default()
        } else {
            MovedPayloads {
                prompts: moved_payloads(
                    &id,
                    "Prompt",
                    &snapshot.prompts,
                    &unsaved.prompts,
                    |prompt| {
                        Ok(MovedPayload {
                            id: prompt.id.to_string(),
                            payload: PromptRow::payload(session_id, prompt)?,
                        })
                    },
                )?,
                turns: moved_payloads(&id, "Turn", &snapshot.turns, &unsaved.turns, |turn| {
                    Ok(MovedPayload {
                        id: turn.id.to_string(),
                        payload: TurnRow::payload(session_id, turn)?,
                    })
                })?,
                messages: moved_payloads(
                    &id,
                    "Message",
                    &snapshot.messages,
                    &unsaved.messages,
                    |message| {
                        Ok(MovedPayload {
                            id: message.id.to_string(),
                            payload: MessageRow::payload(session_id, message)?,
                        })
                    },
                )?,
                activities: moved_payloads(
                    &id,
                    "Activity",
                    &snapshot.activities,
                    &unsaved.activities,
                    |activity| {
                        Ok(MovedPayload {
                            id: activity.id().to_string(),
                            payload: ActivityRow::payload(session_id, activity)?,
                        })
                    },
                )?,
            }
        };
        let subagent_identity = subagent_identity
            .filter(|_| whole)
            .map(|identity| ProviderSubagentIdentityRow::from_identity(&id, identity));
        // Every File Change's diffs the Session holds where it is written
        // whole, and otherwise those replaced since its last save.
        let file_diff_activities = if whole {
            file_diffs.keys().copied().collect::<Vec<_>>()
        } else {
            unsaved
                .file_diffs
                .iter()
                .copied()
                .filter(|activity_id| file_diffs.contains_key(activity_id))
                .collect()
        };
        let file_diffs = file_diff_activities
            .iter()
            .map(|activity_id| {
                FileChangeDiffsRow::of(session_id, *activity_id, file_diffs[activity_id].diffs())
            })
            .collect::<Result<Vec<_>, _>>()?;
        let linked_issues = (whole || unsaved.links)
            .then(|| super::issue_tables::IssueLinkRow::of_session(&id, &snapshot.linked_issues));
        let linked_pull_requests = (whole || unsaved.links).then(|| {
            super::pull_request_link_table::LinkAndWatchRows::of_session(
                &id,
                &snapshot.linked_pull_requests,
                server_watches,
            )
        });
        Ok(Self {
            linked_issues,
            linked_pull_requests,
            session_id,
            whole,
            session,
            prompts,
            turns,
            messages,
            activities,
            moved,
            subagent_identity,
            attachment_ids,
            file_diffs,
            file_diff_activities,
        })
    }
}

/// The rows of `rows` past the `stored` storage holds.
fn unstored<T>(rows: &[T], stored: usize) -> &[T] {
    rows.get(stored..).unwrap_or_default()
}

/// The payload of each row of `rows` at `positions`, encoded by `encode`.
fn moved_payloads<T>(
    session_id: &str,
    kind: &'static str,
    rows: &[T],
    positions: &std::collections::BTreeSet<usize>,
    encode: impl Fn(&T) -> Result<MovedPayload, StorageError>,
) -> Result<Vec<MovedPayload>, StorageError> {
    positions
        .iter()
        .map(|&position| {
            rows.get(position)
                .ok_or_else(|| invalid_session(session_id, kind, "moved row is missing"))
                .and_then(&encode)
        })
        .collect()
}

impl SessionRow {
    #[allow(clippy::too_many_arguments)]
    fn from_parts(
        snapshot: &SessionSnapshot,
        settled_at: Option<SessionTimestamp>,
        viewed_at: Option<SessionTimestamp>,
        created_at: SessionTimestamp,
        updated_at: SessionTimestamp,
        brokered: bool,
        moved_from: Option<&crate::protocol::ExecutionDirectory>,
        heard_peers: &std::collections::BTreeSet<String>,
    ) -> Result<Self, StorageError> {
        let session = &snapshot.session;
        let session_id = session.id;
        Ok(Self {
            id: session_id.to_string(),
            title: snapshot.title.clone(),
            icon: snapshot.icon.clone(),
            settled_at: settled_at
                .map(|settled_at| u64_to_i64(session_id, "settled_at", settled_at.0))
                .transpose()?,
            viewed_at: viewed_at
                .map(|viewed_at| u64_to_i64(session_id, "viewed_at", viewed_at.0))
                .transpose()?,
            created_at: u64_to_i64(session_id, "created_at", created_at.0)?,
            updated_at: u64_to_i64(session_id, "updated_at", updated_at.0)?,
            workspace: Self::session_metadata_payload(session, moved_from)?,
            agent_selection: session
                .agent_selection
                .clone()
                .map(StoredAgentSelection::from)
                .as_ref()
                .map(|selection| encode(session_id, "Agent Selection", selection))
                .transpose()?,
            agent_selection_availability: encode(
                session_id,
                "Agent Selection availability",
                &session.agent_selection_availability,
            )?,
            status: encode(session_id, "Session status", &session.status)?,
            revision: u64_to_i64(session_id, "revision", snapshot.revision.0)?,
            parent_session_id: session.parent.map(|parent| parent.to_string()),
            context_fill: session
                .context_fill
                .as_ref()
                .map(|fill| encode(session_id, "Context Fill", fill))
                .transpose()?,
            brokered,
            remote_parent: session
                .remote_parent
                .as_ref()
                .map(|parent| encode(session_id, "remote parent", parent))
                .transpose()?,
            issue_context: None,
            prompt_cache: session
                .prompt_cache
                .as_ref()
                .map(|cache| encode(session_id, "Prompt Cache", &StoredPromptCache::from(cache)))
                .transpose()?,
            heard_peers: (!heard_peers.is_empty())
                .then(|| encode(session_id, "Peers heard", heard_peers))
                .transpose()?,
            pull_request_context: None,
        })
    }

    pub(super) fn session_metadata_payload(
        session: &Session,
        moved_from: Option<&crate::protocol::ExecutionDirectory>,
    ) -> Result<String, StorageError> {
        encode(
            session.id,
            "Session metadata",
            &StoredSessionMetadata {
                workspace: session.workspace.clone(),
                execution_directory: session.execution_directory.clone(),
                checkout: session.checkout.clone(),
                approval_posture: session.approval_posture.clone(),
                moved_from: moved_from.cloned(),
                pending_move: session.pending_move.clone(),
            },
        )
    }

    /// Where the row's Session's Agent last worked, while it is owed the
    /// note of a Move; `None` for one owed none, or whose metadata cannot be
    /// read, which the Session's own reading reports.
    pub(super) fn moved_from(&self) -> Option<crate::protocol::ExecutionDirectory> {
        serde_json::from_str::<StoredSessionMetadata>(&self.workspace)
            .ok()
            .and_then(|metadata| metadata.moved_from)
    }

    /// The Peers whose words the row's Session has taken. One that cannot be
    /// read is the Session's own failure to be, rather than no Peer heard.
    pub(super) fn heard_peers(&self) -> Result<std::collections::BTreeSet<String>, StorageError> {
        self.heard_peers.as_deref().map_or_else(
            || Ok(Default::default()),
            |peers| decode(&self.id, "Peers heard", peers),
        )
    }

    /// What the Session's Agent is owed of the issues it was started from.
    pub(super) fn issue_context(&self) -> Option<crate::provider::IssueContext> {
        self.owed(self.issue_context.as_deref(), "issue context")
    }

    /// What the Session's Agent is owed of the pull request it was begun on.
    pub(super) fn pull_request_context(&self) -> Option<crate::provider::PullRequestContext> {
        self.owed(self.pull_request_context.as_deref(), "pull request context")
    }

    /// `stored`, a `kind` the Session's first Turn is owed; none where that
    /// no longer decodes, which is said in the Log rather than keeping the
    /// Session from being read.
    fn owed<T: serde::de::DeserializeOwned>(&self, stored: Option<&str>, kind: &str) -> Option<T> {
        serde_json::from_str(stored?)
            .inspect_err(|error| {
                tracing::warn!(session = %self.id, "a Session's {kind} no longer decodes: {error}");
            })
            .ok()
    }

    pub(super) fn into_summary_and_revision(
        self,
    ) -> Result<(SessionSummary, SessionRevision), StorageError> {
        let session_id = self.id.clone();
        let id = parse_id(&session_id, "Session ID", SessionId::from_uuid)?;
        let metadata: StoredSessionMetadata =
            decode(&session_id, "Session metadata", &self.workspace)?;
        let agent_selection = self
            .agent_selection
            .as_deref()
            .map(|value| decode::<StoredAgentSelection>(&session_id, "Agent Selection", value))
            .transpose()?
            .map(AgentSelection::from);
        let approval_posture = metadata.approval_posture;
        let summary = SessionSummary {
            linked_issues: Vec::new(),
            linked_pull_requests: Vec::new(),
            checkout_state: None,
            session: Session {
                checkout: metadata.checkout.clone(),
                context_fill: self
                    .context_fill
                    .as_deref()
                    .map(|fill| decode(&session_id, "Context Fill", fill))
                    .transpose()?,
                prompt_cache: self
                    .prompt_cache
                    .as_deref()
                    .map(|cache| decode::<StoredPromptCache>(&session_id, "Prompt Cache", cache))
                    .transpose()?
                    .map(PromptCache::from),
                id,
                execution_directory: metadata.execution_directory,
                pending_move: metadata.pending_move,
                workspace: metadata.workspace,
                agent_selection,
                agent_selection_availability: decode(
                    &session_id,
                    "Agent Selection availability",
                    &self.agent_selection_availability,
                )?,
                approval_posture,
                status: decode(&session_id, "Session status", &self.status)?,
                working_since: None,
                monitoring_since: None,
                parent: self
                    .parent_session_id
                    .as_deref()
                    .map(|parent| parse_id(parent, "parent Session ID", SessionId::from_uuid))
                    .transpose()?,
                remote_parent: self
                    .remote_parent
                    .as_deref()
                    .map(|parent| decode(&session_id, "remote parent", parent))
                    .transpose()?,
            },
            title: self.title,
            title_pending: false,
            icon: self.icon,
            settled_at: self
                .settled_at
                .map(|settled_at| i64_to_u64(&session_id, "settled_at", settled_at))
                .transpose()?
                .map(SessionTimestamp),
            standing_inputs: SessionStandingInputs {
                pending_questionnaires: Vec::new(),
                submitting_questionnaires: Vec::new(),
                pending_questionnaires_revision: crate::protocol::SessionRevision(0),
                pending_approvals: Vec::new(),
                submitting_approvals: Vec::new(),
                pending_approvals_revision: crate::protocol::SessionRevision(0),
                subagent_interventions: Vec::new(),
                latest_turn: None,
                viewed_at: self
                    .viewed_at
                    .map(|viewed_at| i64_to_u64(&session_id, "viewed_at", viewed_at))
                    .transpose()?
                    .map(SessionTimestamp),
            },
            total_usage: None,
            own_cost: None,
            created_at: SessionTimestamp(i64_to_u64(&session_id, "created_at", self.created_at)?),
            updated_at: SessionTimestamp(i64_to_u64(&session_id, "updated_at", self.updated_at)?),
        };
        let revision = SessionRevision(i64_to_u64(&session_id, "revision", self.revision)?);
        Ok((summary, revision))
    }

    /// Whether the row is a Subagent's: spawned beneath a Session here, or
    /// by a Peer's (ADR 0095). Read from the columns alone, so a row whose
    /// Session cannot be read is still never one of the top-level Sessions.
    pub(super) fn is_child(&self) -> bool {
        self.parent_session_id.is_some() || self.remote_parent.is_some()
    }

    /// The fingerprint of the Peer owning the row's Session, where a Peer
    /// owns it, read as leniently as its column allows: a row whose remote
    /// parent cannot be read whole still names its Peer where that much of
    /// it reads, so the Peer's Pairing ending still deletes it.
    fn peer_fingerprint(&self) -> Option<String> {
        let parent = serde_json::from_str::<serde_json::Value>(self.remote_parent.as_deref()?);
        parent
            .ok()?
            .get("peer_fingerprint")?
            .as_str()
            .map(str::to_owned)
    }

    /// Whether the row is a brokered Subagent's Session, read apart from the
    /// summary because it is a fact about where the Session's Provider work
    /// runs rather than anything a reader is shown.
    pub(super) fn brokered(&self) -> bool {
        self.brokered
    }

    pub(super) fn parent_id(&self) -> Result<Option<SessionId>, StorageError> {
        self.parent_session_id
            .as_deref()
            .map(|id| parse_id(id, "parent Session ID", SessionId::from_uuid))
            .transpose()
    }

    pub(super) fn unreadable_session(&self) -> Result<UnreadableStoredSession, StorageError> {
        let session_id = self.id.clone();
        let metadata = serde_json::from_str::<StoredSessionMetadata>(&self.workspace).ok();
        let checkout = metadata
            .as_ref()
            .and_then(|metadata| metadata.checkout.clone());
        let execution_directory = metadata
            .as_ref()
            .map(|metadata| metadata.execution_directory.clone());
        Ok(UnreadableStoredSession {
            summary: UnreadableSessionSummary {
                id: parse_id(&session_id, "Session ID", SessionId::from_uuid)?,
                title: self.title.clone(),
                created_at: SessionTimestamp(i64_to_u64(
                    &session_id,
                    "created_at",
                    self.created_at,
                )?),
                updated_at: SessionTimestamp(i64_to_u64(
                    &session_id,
                    "updated_at",
                    self.updated_at,
                )?),
                workspace: metadata.map(|metadata| metadata.workspace),
            },
            checkout,
            execution_directory,
            peer_fingerprint: self.peer_fingerprint(),
        })
    }
}

impl PromptRow {
    fn from_prompt(position: RowPosition<'_>, prompt: &Prompt) -> Result<Self, StorageError> {
        Ok(Self {
            id: prompt.id.to_string(),
            session_id: position.stored_session_id.to_owned(),
            row_order: usize_to_i64(position.session_id, "Prompt row order", position.row_order)?,
            admission_order: u64_to_i64(
                position.session_id,
                "Prompt admission order",
                prompt.admission_order.0,
            )?,
            payload: Self::payload(position.session_id, prompt)?,
        })
    }

    fn payload(session_id: SessionId, prompt: &Prompt) -> Result<String, StorageError> {
        encode(
            session_id,
            "Prompt payload",
            &StoredPromptPayload {
                text: Cow::Borrowed(&prompt.text),
                references: Cow::Borrowed(&prompt.references),
                skill_invocations: stored_skill_invocations(&prompt.skill_invocations),
                attachments: Cow::Borrowed(&prompt.attachments),
                delivery: prompt.delivery,
                status: prompt.status,
                withdrawal: prompt.withdrawal,
                author: prompt.author.clone().and_then(StoredAuthor::of),
                taken: prompt.taken,
                refused_in: prompt.refused_in,
            },
        )
    }

    pub(super) fn into_prompt(self) -> Result<Prompt, StorageError> {
        let session_id = self.session_id;
        let payload: StoredPromptPayload = decode(&session_id, "Prompt payload", &self.payload)?;
        Ok(Prompt {
            id: parse_id(&self.id, "Prompt ID", PromptId::from_uuid)?,
            text: payload.text.into_owned(),
            references: payload.references.into_owned(),
            skill_invocations: skill_invocations(payload.skill_invocations),
            attachments: payload.attachments.into_owned(),
            delivery: payload.delivery,
            admission_order: PromptOrder(i64_to_u64(
                &session_id,
                "Prompt admission order",
                self.admission_order,
            )?),
            status: payload.status,
            withdrawal: payload.withdrawal,
            author: payload.author.map(Author::from),
            taken: payload.taken,
            refused_in: payload.refused_in,
        })
    }
}

impl TurnRow {
    fn from_turn(position: RowPosition<'_>, turn: &Turn) -> Result<Self, StorageError> {
        Ok(Self {
            id: turn.id.to_string(),
            session_id: position.stored_session_id.to_owned(),
            prompt_id: turn.prompt_id.map(|prompt_id| prompt_id.to_string()),
            row_order: usize_to_i64(position.session_id, "Turn row order", position.row_order)?,
            payload: Self::payload(position.session_id, turn)?,
        })
    }

    /// A Turn's payload is only metadata, so it is encoded from a copy.
    fn payload(session_id: SessionId, turn: &Turn) -> Result<String, StorageError> {
        encode(
            session_id,
            "Turn payload",
            &StoredTurnPayload {
                compaction_requested: turn.compaction_requested,
                agent: turn.agent.clone().map(StoredAgentIdentity::from),
                status: turn.status,
                started_at: turn.started_at,
                settled_at: turn.settled_at,
                last_output_at: turn.last_output_at,
                usage: turn.usage.clone(),
                cost: turn.cost,
                cost_basis: turn.cost_basis,
                cost_details: turn.cost_details.clone(),
                model_shares: turn.model_shares.clone(),
            },
        )
    }

    pub(super) fn into_turn(self) -> Result<Turn, StorageError> {
        let session_id = self.session_id;
        let payload: StoredTurnPayload = decode(&session_id, "Turn payload", &self.payload)?;
        let turn = Turn {
            id: parse_id(&self.id, "Turn ID", TurnId::from_uuid)?,
            prompt_id: self
                .prompt_id
                .as_deref()
                .map(|prompt_id| parse_id(prompt_id, "Turn Prompt ID", PromptId::from_uuid))
                .transpose()?,
            compaction_requested: payload.compaction_requested,
            agent: payload.agent.map(AgentIdentity::from),
            status: payload.status,
            started_at: payload.started_at,
            settled_at: payload.settled_at,
            last_output_at: payload.last_output_at,
            usage: payload.usage,
            cost: payload.cost,
            cost_basis: payload.cost_basis,
            cost_details: payload.cost_details,
            model_shares: payload.model_shares,
        };
        if !turn.has_valid_cost_attribution() {
            return Err(StorageError::InvalidSession {
                session_id,
                message: "Turn payload has a Cost without exactly one Cost Basis".to_owned(),
            });
        }
        if !turn.has_valid_opening() {
            return Err(StorageError::InvalidSession {
                session_id,
                message: "Turn payload is begun by both a Prompt and a Compaction request"
                    .to_owned(),
            });
        }
        Ok(turn)
    }
}

impl MessageRow {
    fn from_message(
        position: TranscriptPosition<'_>,
        message: &Message,
    ) -> Result<Self, StorageError> {
        Ok(Self {
            id: message.id.to_string(),
            session_id: position.row.stored_session_id.to_owned(),
            turn_id: message.turn_id.to_string(),
            row_order: usize_to_i64(
                position.row.session_id,
                "Message row order",
                position.row.row_order,
            )?,
            transcript_order: usize_to_i64(
                position.row.session_id,
                "Transcript order",
                position.transcript_order,
            )?,
            payload: Self::payload(position.row.session_id, message)?,
        })
    }

    fn payload(session_id: SessionId, message: &Message) -> Result<String, StorageError> {
        encode(
            session_id,
            "Message payload",
            &StoredMessagePayload {
                role: message.role.clone(),
                status: message.status,
                content: Cow::Borrowed(&message.content),
                model: message.model.clone(),
                references: Cow::Borrowed(&message.references),
                skill_invocations: stored_skill_invocations(&message.skill_invocations),
                attachments: Cow::Borrowed(&message.attachments),
                pictures: Cow::Borrowed(&message.pictures),
                truncated: message.truncated,
                author: message.author.clone().and_then(StoredAuthor::of),
            },
        )
    }

    pub(super) fn into_message(self) -> Result<(Message, i64), StorageError> {
        let session_id = self.session_id;
        let payload: StoredMessagePayload = decode(&session_id, "Message payload", &self.payload)?;
        Ok((
            Message {
                id: parse_id(&self.id, "Message ID", MessageId::from_uuid)?,
                turn_id: parse_id(&self.turn_id, "Message Turn ID", TurnId::from_uuid)?,
                role: payload.role,
                status: payload.status,
                content: payload.content.into_owned(),
                model: payload.model,
                references: payload.references.into_owned(),
                skill_invocations: skill_invocations(payload.skill_invocations),
                attachments: payload.attachments.into_owned(),
                pictures: payload.pictures.into_owned(),
                truncated: payload.truncated,
                author: payload.author.map(Author::from),
            },
            self.transcript_order,
        ))
    }
}

impl ActivityRow {
    fn from_activity(
        position: TranscriptPosition<'_>,
        activity: &Activity,
    ) -> Result<Self, StorageError> {
        Ok(Self {
            id: activity.id().to_string(),
            session_id: position.row.stored_session_id.to_owned(),
            turn_id: activity.turn_id().map(|turn_id| turn_id.to_string()),
            row_order: usize_to_i64(
                position.row.session_id,
                "Activity row order",
                position.row.row_order,
            )?,
            transcript_order: usize_to_i64(
                position.row.session_id,
                "Transcript order",
                position.transcript_order,
            )?,
            payload: Self::payload(position.row.session_id, activity)?,
        })
    }

    /// The row of `activity`, about to take its place after everything
    /// `snapshot` holds.
    pub(super) fn next_of(
        snapshot: &crate::protocol::SessionSnapshot,
        activity: &Activity,
    ) -> Result<Self, StorageError> {
        let session_id = snapshot.session.id;
        let id = session_id.to_string();
        Self::from_activity(
            TranscriptPosition {
                row: RowPosition::new(session_id, &id, snapshot.activities.len()),
                transcript_order: snapshot.transcript.len(),
            },
            activity,
        )
    }

    pub(super) fn payload(
        session_id: SessionId,
        activity: &Activity,
    ) -> Result<String, StorageError> {
        let Some(payload) = StoredActivityPayload::of(activity) else {
            return Err(StorageError::Write {
                session_id,
                message: format!(
                    "Activity {} is of a kind this build does not know, and is never stored",
                    activity.id()
                ),
            });
        };
        encode(session_id, "Activity payload", &payload)
    }

    /// The stored identity of the Session whose Transcript holds the row.
    pub(super) fn session_id(&self) -> &str {
        &self.session_id
    }

    pub(super) fn into_activity(self) -> Result<(Activity, i64), StorageError> {
        let session_id = self.session_id;
        let id = parse_id(&self.id, "Activity ID", ActivityId::from_uuid)?;
        let turn_id = self
            .turn_id
            .as_deref()
            .map(|turn_id| parse_id(turn_id, "Activity Turn ID", TurnId::from_uuid))
            .transpose()?;
        let payload: StoredActivityPayload =
            decode(&session_id, "Activity payload", &self.payload)?;
        let activity = payload.into_activity(id, turn_id).ok_or_else(|| {
            invalid_session(
                &session_id,
                "Activity Turn ID",
                "an Activity of its kind belongs to a Turn",
            )
        })?;
        Ok((activity, self.transcript_order))
    }
}

#[derive(Clone, Copy, Eq, Hash, PartialEq)]
enum TranscriptIdentity {
    Message(MessageId),
    Activity(ActivityId),
}

/// The identity `item` is stored by, or `None` for one of a kind this build
/// does not know, which is never stored.
fn transcript_identity(item: TranscriptItem) -> Option<TranscriptIdentity> {
    Some(match item {
        TranscriptItem::Message { message_id } => TranscriptIdentity::Message(message_id),
        TranscriptItem::Activity { activity_id } => TranscriptIdentity::Activity(activity_id),
        TranscriptItem::Unknown => return None,
    })
}

/// A Session's Prompt Cache as storage holds it: the moment it lapses and the
/// Model whose call wrote it, but never the Lapse Penalty, which is a
/// forecast, nor when a pending scheduled Compaction falls due, which is a
/// judgement: both are figured afresh once the Session is read back.
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct StoredPromptCache {
    lapses_at: SessionTimestamp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    written_in: Option<crate::protocol::TurnId>,
    written_by: crate::protocol::ModelId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    lifetime_ms: Option<u64>,
    #[serde(
        default,
        skip_serializing_if = "crate::protocol::CacheWritePrice::is_default"
    )]
    write_price: crate::protocol::CacheWritePrice,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    prompt_limit_tokens: Option<u64>,
}

impl From<&PromptCache> for StoredPromptCache {
    fn from(cache: &PromptCache) -> Self {
        Self {
            lapses_at: cache.lapses_at,
            written_in: cache.written_in,
            written_by: cache.written_by.clone(),
            lifetime_ms: cache.lifetime_ms,
            write_price: cache.write_price,
            prompt_limit_tokens: cache.prompt_limit_tokens,
        }
    }
}

impl From<StoredPromptCache> for PromptCache {
    fn from(stored: StoredPromptCache) -> Self {
        Self {
            lapses_at: stored.lapses_at,
            written_in: stored.written_in,
            written_by: stored.written_by,
            lifetime_ms: stored.lifetime_ms,
            write_price: stored.write_price,
            prompt_limit_tokens: stored.prompt_limit_tokens,
            lapse_penalty: None,
            compaction_due_at: None,
        }
    }
}

/// Session metadata needed by listings and restoration stays readable without
/// opening the Transcript.
#[derive(Deserialize, Serialize)]
struct StoredSessionMetadata {
    workspace: Workspace,
    checkout: Option<crate::protocol::CheckoutAssociation>,
    execution_directory: crate::protocol::ExecutionDirectory,
    approval_posture: Option<crate::protocol::SessionApprovalPosture>,
    /// Where the Session's Agent last worked, while the Session has Moved
    /// since and its Agent has yet to be told (ADR 0059).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    moved_from: Option<crate::protocol::ExecutionDirectory>,
    /// The Move waiting for the Session's own Turn to settle, which a restart
    /// must find without reading the Session's history (ADR 0059).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pending_move: Option<crate::protocol::PendingMove>,
}

#[derive(Deserialize, Serialize)]
struct StoredAgentIdentity {
    agent: AgentId,
    selection: StoredAgentSelection,
}

impl From<AgentIdentity> for StoredAgentIdentity {
    fn from(identity: AgentIdentity) -> Self {
        Self {
            agent: identity.agent,
            selection: identity.selection.into(),
        }
    }
}

impl From<StoredAgentIdentity> for AgentIdentity {
    fn from(identity: StoredAgentIdentity) -> Self {
        Self {
            agent: identity.agent,
            selection: identity.selection.into(),
        }
    }
}

#[derive(Deserialize, Serialize)]
struct StoredAgentSelection {
    provider: ProviderId,
    model: ModelId,
    options: Vec<StoredModelOptionSelection>,
}

impl From<AgentSelection> for StoredAgentSelection {
    fn from(selection: AgentSelection) -> Self {
        Self {
            provider: selection.provider,
            model: selection.model,
            // A value of a kind this build does not know is never stored.
            options: selection
                .options
                .into_iter()
                .filter_map(StoredModelOptionSelection::of)
                .collect(),
        }
    }
}

impl From<StoredAgentSelection> for AgentSelection {
    fn from(selection: StoredAgentSelection) -> Self {
        Self {
            provider: selection.provider,
            model: selection.model,
            options: selection.options.into_iter().map(Into::into).collect(),
        }
    }
}

#[derive(Deserialize, Serialize)]
struct StoredModelOptionSelection {
    id: ModelOptionId,
    value: StoredModelOptionValue,
}

impl StoredModelOptionSelection {
    fn of(selection: ModelOptionSelection) -> Option<Self> {
        Some(Self {
            id: selection.id,
            value: StoredModelOptionValue::of(selection.value)?,
        })
    }
}

impl From<StoredModelOptionSelection> for ModelOptionSelection {
    fn from(selection: StoredModelOptionSelection) -> Self {
        Self {
            id: selection.id,
            value: selection.value.into(),
        }
    }
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum StoredModelOptionValue {
    Select { choice: ModelOptionChoiceId },
    Toggle { enabled: bool },
}

impl StoredModelOptionValue {
    fn of(value: ModelOptionValue) -> Option<Self> {
        Some(match value {
            ModelOptionValue::Select { choice } => Self::Select { choice },
            ModelOptionValue::Toggle { enabled } => Self::Toggle { enabled },
            ModelOptionValue::Unknown => return None,
        })
    }
}

impl From<StoredModelOptionValue> for ModelOptionValue {
    fn from(value: StoredModelOptionValue) -> Self {
        match value {
            StoredModelOptionValue::Select { choice } => Self::Select { choice },
            StoredModelOptionValue::Toggle { enabled } => Self::Toggle { enabled },
        }
    }
}

/// A Prompt's payload, which borrows the Prompt's content to encode it and
/// owns what it decodes.
#[derive(Deserialize, Serialize)]
struct StoredPromptPayload<'a> {
    text: Cow<'a, str>,
    skill_invocations: Vec<StoredSkillInvocation>,
    #[serde(default, skip_serializing_if = "no_references")]
    references: Cow<'a, [crate::protocol::ReferenceBinding]>,
    /// Absent when the Prompt binds none.
    #[serde(default, skip_serializing_if = "binds_none")]
    attachments: Cow<'a, [AttachmentBinding]>,
    delivery: PromptDelivery,
    status: PromptStatus,
    /// Absent unless the Session withdrew the Prompt of its own accord.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    withdrawal: Option<PromptWithdrawal>,
    /// Absent for a Prompt the user sent themselves.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    author: Option<StoredAuthor>,
    /// Absent for a Prompt no Turn took.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    taken: Option<crate::protocol::PromptTaking>,
    /// Absent for a Prompt no Provider refused as a steer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    refused_in: Option<TurnId>,
}

/// Who sent a Prompt or gave an Answer on the user's behalf, as stored with
/// the Prompt, the Message it became, and the Questionnaire answered — kept
/// apart from the protocol's so renaming a protocol field cannot strand what
/// is already written.
#[derive(Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum StoredAuthor {
    Sidekick {
        session_id: SessionId,
        title: String,
    },
    PeerSidekick {
        peer: String,
        #[serde(default)]
        fingerprint: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        act: Option<crate::protocol::ActId>,
    },
}

impl StoredAuthor {
    /// How `author` is stored, or `None` for one of a kind this build does
    /// not know, which is never stored.
    fn of(author: Author) -> Option<Self> {
        Some(match author {
            Author::Sidekick { session_id, title } => Self::Sidekick { session_id, title },
            Author::PeerSidekick {
                peer,
                fingerprint,
                act,
            } => Self::PeerSidekick {
                peer,
                fingerprint,
                act,
            },
            Author::Unknown => return None,
        })
    }
}

impl From<StoredAuthor> for Author {
    fn from(author: StoredAuthor) -> Self {
        match author {
            StoredAuthor::Sidekick { session_id, title } => Self::Sidekick { session_id, title },
            StoredAuthor::PeerSidekick {
                peer,
                fingerprint,
                act,
            } => Self::PeerSidekick {
                peer,
                fingerprint,
                act,
            },
        }
    }
}

/// A Skill Invocation as stored, kept apart from the protocol's so renaming
/// a protocol field cannot strand the Prompts and Messages already written.
#[derive(Deserialize, Serialize)]
struct StoredSkillInvocation {
    skill_id: SkillId,
    name: String,
    scope: Option<String>,
    span: StoredTextSpan,
}

#[derive(Deserialize, Serialize)]
struct StoredTextSpan {
    start: u32,
    end: u32,
}

impl From<SkillInvocation> for StoredSkillInvocation {
    fn from(invocation: SkillInvocation) -> Self {
        Self {
            skill_id: invocation.skill_id,
            name: invocation.name,
            scope: invocation.scope,
            span: StoredTextSpan {
                start: invocation.span.start,
                end: invocation.span.end,
            },
        }
    }
}

impl From<StoredSkillInvocation> for SkillInvocation {
    fn from(invocation: StoredSkillInvocation) -> Self {
        Self {
            skill_id: invocation.skill_id,
            name: invocation.name,
            scope: invocation.scope,
            span: TextSpan {
                start: invocation.span.start,
                end: invocation.span.end,
            },
        }
    }
}

fn stored_skill_invocations(invocations: &[SkillInvocation]) -> Vec<StoredSkillInvocation> {
    invocations.iter().cloned().map(Into::into).collect()
}

fn no_references(references: &[crate::protocol::ReferenceBinding]) -> bool {
    references.is_empty()
}

fn binds_none(attachments: &[AttachmentBinding]) -> bool {
    attachments.is_empty()
}

fn skill_invocations(invocations: Vec<StoredSkillInvocation>) -> Vec<SkillInvocation> {
    invocations.into_iter().map(Into::into).collect()
}

#[derive(Deserialize, Serialize)]
struct StoredTurnPayload {
    /// The Compaction request that began the Turn, the user's or Shaman's,
    /// which a Continuation's absent Prompt alone would not say. Absent when
    /// no request began it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    compaction_requested: Option<crate::protocol::CompactionRequest>,
    agent: Option<StoredAgentIdentity>,
    status: TurnStatus,
    started_at: Option<SessionTimestamp>,
    settled_at: Option<SessionTimestamp>,
    last_output_at: Option<SessionTimestamp>,
    usage: Option<Usage>,
    cost: Option<Cost>,
    cost_basis: Option<CostBasis>,
    cost_details: Option<crate::protocol::CostDetails>,
    /// Absent on every Turn stored before Shaman kept Model Shares, and on
    /// every Turn whose Provider stated none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    model_shares: Vec<crate::protocol::ModelShare>,
}

/// A Message's payload, which borrows the Message's content to encode it and
/// owns what it decodes.
#[derive(Deserialize, Serialize)]
struct StoredMessagePayload<'a> {
    role: MessageRole,
    status: MessageStatus,
    content: Cow<'a, str>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    model: Option<crate::protocol::ModelAttribution>,
    skill_invocations: Vec<StoredSkillInvocation>,
    #[serde(default, skip_serializing_if = "no_references")]
    references: Cow<'a, [crate::protocol::ReferenceBinding]>,
    /// Absent when the Message binds none.
    #[serde(default, skip_serializing_if = "binds_none")]
    attachments: Cow<'a, [AttachmentBinding]>,
    /// What became of each picture an Agent Message names, once its
    /// pictures were read; absent until then, and for every other Message.
    #[serde(default, skip_serializing_if = "<[_]>::is_empty")]
    pictures: Cow<'a, [crate::protocol::MessagePicture]>,
    truncated: bool,
    /// Absent for every Message but a user Message delivered from a Prompt
    /// sent on the user's behalf.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    author: Option<StoredAuthor>,
}

/// An Activity's payload, which borrows the Activity's content to encode it
/// and owns what it decodes.
#[derive(Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum StoredActivityPayload<'a> {
    Approval {
        approval: Cow<'a, crate::protocol::Approval>,
        tool_activity_id: Option<ActivityId>,
        detail_truncated: bool,
        outcome: crate::protocol::ApprovalOutcome,
        decision: Option<crate::protocol::Decision>,
        follow_up_error: Option<Cow<'a, str>>,
        /// Absent for one asked before Shaman recorded when.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        asked_at: Option<SessionTimestamp>,
    },
    Questionnaire {
        questionnaire: Cow<'a, crate::protocol::Questionnaire>,
        outcome: crate::protocol::QuestionnaireOutcome,
        answer: Option<Cow<'a, crate::protocol::Answer>>,
        /// Absent for a Questionnaire the user answered or declined
        /// themselves, and for one neither.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        author: Option<StoredAuthor>,
        /// Absent for one asked, or settled, before Shaman recorded when.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        asked_at: Option<SessionTimestamp>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        settled_at: Option<SessionTimestamp>,
    },
    Status {
        text: Cow<'a, str>,
    },
    Error {
        text: Cow<'a, str>,
    },
    ModelCalls {
        calls: Cow<'a, [crate::protocol::ModelAttribution]>,
    },
    Command {
        status: ActivityStatus,
        command: Cow<'a, str>,
        cwd: Option<PathBuf>,
        output: Cow<'a, str>,
        output_truncated: bool,
        exit_status: Option<i32>,
        /// The file it reads, as its Provider said.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        read: Option<Cow<'a, crate::protocol::FileRead>>,
    },
    FileChange {
        status: ActivityStatus,
        changes: Vec<StoredFileChange>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        diff_summary: Option<Cow<'a, crate::protocol::FileChangeDiffSummary>>,
    },
    ToolCall {
        status: ActivityStatus,
        name: Cow<'a, str>,
        server: Option<Cow<'a, str>>,
        input: Cow<'a, str>,
        input_truncated: bool,
        output: Cow<'a, str>,
        output_truncated: bool,
        omitted_parts: u32,
        /// What became of each picture its result returned, once it settled;
        /// absent where it returned none, and for every row written before a
        /// Server kept any.
        #[serde(default, skip_serializing_if = "<[_]>::is_empty")]
        pictures: Cow<'a, [crate::protocol::PictureOutcome]>,
        /// The file it reads, as its Provider said.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        read: Option<Cow<'a, crate::protocol::FileRead>>,
    },
    Reasoning {
        status: ActivityStatus,
        title: Option<Cow<'a, str>>,
        content: Cow<'a, str>,
        content_truncated: bool,
        duration_ms: Option<u64>,
    },
    Subagent {
        status: ActivityStatus,
        name: Cow<'a, str>,
        description: Cow<'a, str>,
        model: Option<ModelId>,
        session_id: SessionId,
        brokered: bool,
        duration_ms: Option<u64>,
        /// Absent for a row stood before Shaman recorded when.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        delegated_at: Option<SessionTimestamp>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        origin: Option<Cow<'a, str>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        origin_fingerprint: Option<Cow<'a, str>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        workspace_path: Option<Cow<'a, Path>>,
    },
    WatchOutcome {
        status: crate::protocol::WatchOutcomeStatus,
        description: Cow<'a, str>,
        summary: Option<Cow<'a, str>>,
    },
    Compaction {
        status: ActivityStatus,
        trigger: crate::protocol::CompactionTrigger,
        instructions: Option<Cow<'a, str>>,
        before_tokens: Option<u64>,
        after_tokens: Option<u64>,
        error: Option<Cow<'a, str>>,
        summary: Option<Cow<'a, str>>,
        summary_truncated: bool,
    },
    Route {
        decision: Cow<'a, crate::protocol::RouteDecision>,
    },
    Reroute {
        reroute: Cow<'a, crate::protocol::Reroute>,
    },
    Move {
        status: ActivityStatus,
        from: Cow<'a, crate::protocol::MoveLocation>,
        to: Cow<'a, crate::protocol::MoveLocation>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<Cow<'a, str>>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        new_worktree: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        to_checkout: Option<Cow<'a, crate::protocol::CheckoutId>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        settled_at: Option<usize>,
    },
}

impl StoredActivityPayload<'_> {
    /// The Activity this payload stores, in `turn_id` — `None` for one of
    /// a kind that belongs to a Turn but was stored with none.
    fn into_activity(self, id: ActivityId, turn_id: Option<TurnId>) -> Option<Activity> {
        Some(match self {
            Self::Approval {
                approval,
                tool_activity_id,
                detail_truncated,
                outcome,
                decision,
                follow_up_error,
                asked_at,
            } => Activity::Approval {
                id,
                turn_id: turn_id?,
                approval: approval.into_owned(),
                tool_activity_id,
                detail_truncated,
                outcome,
                decision,
                follow_up_error: owned(follow_up_error),
                asked_at,
            },
            Self::Questionnaire {
                questionnaire,
                outcome,
                answer,
                author,
                asked_at,
                settled_at,
            } => Activity::Questionnaire {
                id,
                turn_id: turn_id?,
                questionnaire: questionnaire.into_owned(),
                outcome,
                answer: answer.map(Cow::into_owned),
                author: author.map(Author::from),
                asked_at,
                settled_at,
            },
            Self::Status { text } => Activity::Status {
                id,
                turn_id: turn_id?,
                text: text.into_owned(),
            },
            Self::Route { decision } => Activity::Route {
                id,
                turn_id: turn_id?,
                decision: decision.into_owned(),
            },
            Self::Reroute { reroute } => Activity::Reroute {
                id,
                turn_id: turn_id?,
                reroute: reroute.into_owned(),
            },
            Self::ModelCalls { calls } => Activity::ModelCalls {
                id,
                turn_id: turn_id?,
                calls: calls.into_owned(),
            },
            Self::Error { text } => Activity::Error {
                id,
                turn_id: turn_id?,
                text: text.into_owned(),
            },
            Self::Command {
                status,
                command,
                cwd,
                output,
                output_truncated,
                exit_status,
                read,
            } => Activity::Command {
                read: read.map(Cow::into_owned),
                id,
                turn_id: turn_id?,
                status,
                command: command.into_owned(),
                cwd,
                output: output.into_owned(),
                output_truncated,
                exit_status,
            },
            Self::FileChange {
                status,
                changes,
                diff_summary,
            } => Activity::FileChange {
                id,
                turn_id: turn_id?,
                status,
                changes: changes.into_iter().map(Into::into).collect(),
                diff_summary: diff_summary.map(Cow::into_owned),
            },
            Self::ToolCall {
                status,
                name,
                server,
                input,
                input_truncated,
                output,
                output_truncated,
                omitted_parts,
                pictures,
                read,
            } => Activity::ToolCall {
                read: read.map(Cow::into_owned),
                id,
                turn_id: turn_id?,
                status,
                name: name.into_owned(),
                server: owned(server),
                input: input.into_owned(),
                input_truncated,
                output: output.into_owned(),
                output_truncated,
                omitted_parts,
                pictures: pictures.into_owned(),
                progress: None,
            },
            Self::Reasoning {
                status,
                title,
                content,
                content_truncated,
                duration_ms,
            } => Activity::Reasoning {
                id,
                turn_id: turn_id?,
                status,
                title: owned(title),
                content: content.into_owned(),
                content_truncated,
                duration_ms,
            },
            Self::Subagent {
                status,
                name,
                description,
                model,
                session_id,
                brokered,
                duration_ms,
                delegated_at,
                origin,
                origin_fingerprint,
                workspace_path,
            } => Activity::Subagent {
                id,
                turn_id: turn_id?,
                status,
                name: name.into_owned(),
                description: description.into_owned(),
                model,
                session_id,
                brokered,
                duration_ms,
                delegated_at,
                origin: owned(origin),
                origin_fingerprint: owned(origin_fingerprint),
                workspace_path: workspace_path.map(Cow::into_owned),
            },
            Self::WatchOutcome {
                status,
                description,
                summary,
            } => Activity::WatchOutcome {
                id,
                turn_id: turn_id?,
                status,
                description: description.into_owned(),
                summary: owned(summary),
            },
            Self::Compaction {
                status,
                trigger,
                instructions,
                before_tokens,
                after_tokens,
                error,
                summary,
                summary_truncated,
            } => Activity::Compaction {
                id,
                turn_id: turn_id?,
                status,
                trigger,
                instructions: owned(instructions),
                before_tokens,
                after_tokens,
                error: owned(error),
                summary: owned(summary),
                summary_truncated,
            },
            Self::Move {
                status,
                from,
                to,
                error,
                new_worktree,
                to_checkout,
                settled_at,
            } => Activity::Move {
                id,
                status,
                from: from.into_owned(),
                to: to.into_owned(),
                error: owned(error),
                new_worktree,
                to_checkout: to_checkout.map(Cow::into_owned),
                settled_at,
            },
        })
    }
}

impl<'a> StoredActivityPayload<'a> {
    /// The payload `activity` is stored as, or `None` for a placeholder of a
    /// kind this build does not know, which is never stored: a Server
    /// records no such Activity of its own, and one stored would leave a
    /// later build that knows the kind nothing of it to read.
    fn of(activity: &'a Activity) -> Option<Self> {
        Some(match activity {
            Activity::Unknown { .. } => return None,
            Activity::Approval {
                approval,
                tool_activity_id,
                detail_truncated,
                outcome,
                decision,
                follow_up_error,
                asked_at,
                ..
            } => Self::Approval {
                approval: Cow::Borrowed(approval),
                tool_activity_id: *tool_activity_id,
                detail_truncated: *detail_truncated,
                outcome: *outcome,
                decision: *decision,
                follow_up_error: borrowed(follow_up_error),
                asked_at: *asked_at,
            },
            Activity::Questionnaire {
                questionnaire,
                outcome,
                answer,
                author,
                asked_at,
                settled_at,
                ..
            } => Self::Questionnaire {
                questionnaire: Cow::Borrowed(questionnaire),
                outcome: *outcome,
                answer: answer.as_ref().map(Cow::Borrowed),
                author: author.clone().and_then(StoredAuthor::of),
                asked_at: *asked_at,
                settled_at: *settled_at,
            },
            Activity::Status { text, .. } => Self::Status {
                text: Cow::Borrowed(text),
            },
            Activity::Route { decision, .. } => Self::Route {
                decision: Cow::Borrowed(decision),
            },
            Activity::Reroute { reroute, .. } => Self::Reroute {
                reroute: Cow::Borrowed(reroute),
            },
            Activity::ModelCalls { calls, .. } => Self::ModelCalls {
                calls: Cow::Borrowed(calls),
            },
            Activity::Error { text, .. } => Self::Error {
                text: Cow::Borrowed(text),
            },
            Activity::Command {
                status,
                command,
                cwd,
                output,
                output_truncated,
                exit_status,
                read,
                ..
            } => Self::Command {
                status: *status,
                command: Cow::Borrowed(command),
                cwd: cwd.clone(),
                output: Cow::Borrowed(output),
                output_truncated: *output_truncated,
                exit_status: *exit_status,
                read: read.as_ref().map(Cow::Borrowed),
            },
            Activity::FileChange {
                status,
                changes,
                diff_summary,
                ..
            } => Self::FileChange {
                status: *status,
                changes: changes
                    .iter()
                    .cloned()
                    .filter_map(StoredFileChange::of)
                    .collect(),
                diff_summary: diff_summary.as_ref().map(Cow::Borrowed),
            },
            Activity::ToolCall {
                status,
                name,
                server,
                input,
                input_truncated,
                output,
                output_truncated,
                omitted_parts,
                pictures,
                read,
                ..
            } => Self::ToolCall {
                status: *status,
                name: Cow::Borrowed(name),
                server: borrowed(server),
                input: Cow::Borrowed(input),
                input_truncated: *input_truncated,
                output: Cow::Borrowed(output),
                output_truncated: *output_truncated,
                omitted_parts: *omitted_parts,
                pictures: Cow::Borrowed(pictures),
                read: read.as_ref().map(Cow::Borrowed),
            },
            Activity::Reasoning {
                status,
                title,
                content,
                content_truncated,
                duration_ms,
                ..
            } => Self::Reasoning {
                status: *status,
                title: borrowed(title),
                content: Cow::Borrowed(content),
                content_truncated: *content_truncated,
                duration_ms: *duration_ms,
            },
            Activity::Subagent {
                status,
                name,
                description,
                model,
                session_id,
                brokered,
                duration_ms,
                delegated_at,
                origin,
                origin_fingerprint,
                workspace_path,
                ..
            } => Self::Subagent {
                status: *status,
                name: Cow::Borrowed(name),
                description: Cow::Borrowed(description),
                model: model.clone(),
                session_id: *session_id,
                brokered: *brokered,
                duration_ms: *duration_ms,
                delegated_at: *delegated_at,
                origin: borrowed(origin),
                origin_fingerprint: borrowed(origin_fingerprint),
                workspace_path: workspace_path.as_deref().map(Cow::Borrowed),
            },
            Activity::WatchOutcome {
                status,
                description,
                summary,
                ..
            } => Self::WatchOutcome {
                status: *status,
                description: Cow::Borrowed(description),
                summary: borrowed(summary),
            },
            Activity::Compaction {
                status,
                trigger,
                instructions,
                before_tokens,
                after_tokens,
                error,
                summary,
                summary_truncated,
                ..
            } => Self::Compaction {
                status: *status,
                trigger: *trigger,
                instructions: borrowed(instructions),
                before_tokens: *before_tokens,
                after_tokens: *after_tokens,
                error: borrowed(error),
                summary: borrowed(summary),
                summary_truncated: *summary_truncated,
            },
            Activity::Move {
                status,
                from,
                to,
                error,
                new_worktree,
                to_checkout,
                settled_at,
                ..
            } => Self::Move {
                status: *status,
                from: Cow::Borrowed(from),
                to: Cow::Borrowed(to),
                error: borrowed(error),
                new_worktree: *new_worktree,
                to_checkout: to_checkout.as_ref().map(Cow::Borrowed),
                settled_at: *settled_at,
            },
        })
    }
}

fn borrowed(text: &Option<String>) -> Option<Cow<'_, str>> {
    text.as_deref().map(Cow::Borrowed)
}

fn owned(text: Option<Cow<'_, str>>) -> Option<String> {
    text.map(Cow::into_owned)
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum StoredFileChange {
    Add {
        path: PathBuf,
    },
    Delete {
        path: PathBuf,
    },
    Update {
        path: PathBuf,
        moved_to: Option<PathBuf>,
    },
}

impl StoredFileChange {
    /// How `change` is stored, or `None` for one of a kind this build does
    /// not know, which is never stored.
    fn of(change: FileChange) -> Option<Self> {
        Some(match change {
            FileChange::Add { path } => Self::Add { path },
            FileChange::Delete { path } => Self::Delete { path },
            FileChange::Update { path, moved_to } => Self::Update { path, moved_to },
            FileChange::Unknown => return None,
        })
    }
}

impl From<StoredFileChange> for FileChange {
    fn from(change: StoredFileChange) -> Self {
        match change {
            StoredFileChange::Add { path } => Self::Add { path },
            StoredFileChange::Delete { path } => Self::Delete { path },
            StoredFileChange::Update { path, moved_to } => Self::Update { path, moved_to },
        }
    }
}

fn usize_to_i64(
    session_id: SessionId,
    field: &'static str,
    value: usize,
) -> Result<i64, StorageError> {
    i64::try_from(value).map_err(|error| StorageError::Write {
        session_id,
        message: format!("encode {field}: {error}"),
    })
}

fn u64_to_i64(session_id: SessionId, field: &'static str, value: u64) -> Result<i64, StorageError> {
    i64::try_from(value).map_err(|error| StorageError::Write {
        session_id,
        message: format!("encode {field}: {error}"),
    })
}

fn i64_to_u64(session_id: &str, field: &'static str, value: i64) -> Result<u64, StorageError> {
    u64::try_from(value).map_err(|error| invalid_session(session_id, field, error))
}

fn encode<T: Serialize>(
    session_id: SessionId,
    field: &'static str,
    value: &T,
) -> Result<String, StorageError> {
    serde_json::to_string(value).map_err(|error| StorageError::Write {
        session_id,
        message: format!("encode {field}: {error}"),
    })
}

fn decode<T: DeserializeOwned>(
    session_id: &str,
    field: &'static str,
    value: &str,
) -> Result<T, StorageError> {
    serde_json::from_str(value).map_err(|error| invalid_session(session_id, field, error))
}

fn parse_id<T>(
    value: &str,
    field: &'static str,
    constructor: impl FnOnce(Uuid) -> T,
) -> Result<T, StorageError> {
    Uuid::parse_str(value)
        .map(constructor)
        .map_err(|error| invalid_session(value, field, error))
}

fn invalid_session(
    session_id: &str,
    field: &'static str,
    error: impl fmt::Display,
) -> StorageError {
    StorageError::InvalidSession {
        session_id: session_id.to_owned(),
        message: format!("invalid {field}: {error}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // The stored shape is storage's own, so it holds when the protocol's
    // Skill Invocation is renamed.
    #[test]
    fn a_prompt_stored_with_a_skill_invocation_span_stays_readable() {
        let prompt = PromptRow {
            id: "0199a0cc-7f41-7e0b-a6b8-1f2e3d4c5b6a".to_owned(),
            session_id: "c59a2193-9a99-48a9-91e7-ff1f6b9ee239".to_owned(),
            row_order: 0,
            admission_order: 0,
            payload: r#"{"text":"$implement #204","skill_invocations":[{"skill_id":"claude-implement","name":"implement","scope":"User","span":{"start":0,"end":10}}],"delivery":"steer","status":"delivered"}"#.to_owned(),
        }
        .into_prompt()
        .expect("decode a Prompt stored with a Skill Invocation span");

        assert_eq!(
            prompt.skill_invocations,
            vec![SkillInvocation {
                skill_id: SkillId::new("claude-implement"),
                name: "implement".to_owned(),
                scope: Some("User".to_owned()),
                span: TextSpan { start: 0, end: 10 },
            }]
        );
        assert_eq!(prompt.withdrawal, None, "it says nothing of a withdrawal");
        assert_eq!(
            prompt.author, None,
            "a Prompt stored before authors were is the user's own"
        );
    }

    #[test]
    fn an_activity_of_a_kind_this_build_does_not_know_is_refused_rather_than_stored() {
        let session_id = SessionId::new();
        let placeholder = Activity::Unknown {
            id: ActivityId::new(),
            turn_id: Some(TurnId::new()),
            kind: "deploy_preview".to_owned(),
        };

        let refused = ActivityRow::payload(session_id, &placeholder);

        assert!(
            matches!(
                &refused,
                Err(StorageError::Write { session_id: refused, message })
                    if *refused == session_id && message.contains("never stored")
            ),
            "{refused:?}"
        );
    }

    #[test]
    fn a_prompt_the_session_withdrew_is_stored_with_why() {
        let session_id = SessionId::new();
        let stored_session_id = session_id.to_string();
        let withdrawn = Prompt {
            id: PromptId::new(),
            text: "Now the lexer".to_owned(),
            references: Vec::new(),
            skill_invocations: Vec::new(),
            attachments: Vec::new(),
            delivery: PromptDelivery::Steer,
            admission_order: PromptOrder(3),
            status: PromptStatus::Cancelled,
            withdrawal: Some(PromptWithdrawal::CompactionUnfinished {
                turn_id: TurnId::new(),
            }),
            author: None,
            taken: None,
            refused_in: None,
        };
        let row = PromptRow::from_prompt(
            RowPosition::new(session_id, &stored_session_id, 2),
            &withdrawn,
        )
        .expect("store a withdrawn Prompt");
        assert_eq!(row.into_prompt().expect("read it back"), withdrawn);

        let cancelled = Prompt {
            withdrawal: None,
            ..withdrawn
        };
        let row = PromptRow::from_prompt(
            RowPosition::new(session_id, &stored_session_id, 2),
            &cancelled,
        )
        .expect("store a cancelled Prompt");
        assert!(
            !row.payload.contains("withdrawal"),
            "a Prompt withdrawn for no reason of the Session's own stores none: {}",
            row.payload
        );
        assert_eq!(row.into_prompt().expect("read it back"), cancelled);
    }

    #[test]
    fn a_sidekicks_prompt_and_the_message_it_became_are_read_back_naming_the_sidekick() {
        for author in [
            Author::Sidekick {
                session_id: SessionId::new(),
                title: "Tidy the listing".to_owned(),
            },
            Author::PeerSidekick {
                peer: "laptop".to_owned(),
                fingerprint: "ab12cd34ef56".to_owned(),
                act: None,
            },
        ] {
            a_prompt_and_its_message_are_read_back_naming(author);
        }
    }

    /// Read back naming its author, and the Turn that took it, when.
    fn a_prompt_and_its_message_are_read_back_naming(author: Author) {
        let session_id = SessionId::new();
        let stored_session_id = session_id.to_string();
        let prompt = Prompt {
            id: PromptId::new(),
            text: "Pick this back up".to_owned(),
            references: Vec::new(),
            skill_invocations: Vec::new(),
            attachments: Vec::new(),
            delivery: PromptDelivery::Queue,
            admission_order: PromptOrder(2),
            status: PromptStatus::Delivered,
            taken: Some(crate::protocol::PromptTaking {
                turn_id: TurnId::new(),
                taken_at: Some(SessionTimestamp(7)),
            }),
            author: Some(author.clone()),
            withdrawal: None,
            refused_in: None,
        };
        let message = Message {
            id: MessageId::new(),
            turn_id: TurnId::new(),
            role: MessageRole::User,
            status: MessageStatus::Completed,
            content: prompt.text.clone(),
            model: None,
            references: Vec::new(),
            skill_invocations: Vec::new(),
            attachments: Vec::new(),
            pictures: Vec::new(),
            truncated: false,
            author: Some(author),
        };

        let read_prompt =
            PromptRow::from_prompt(RowPosition::new(session_id, &stored_session_id, 0), &prompt)
                .expect("store the Prompt")
                .into_prompt()
                .expect("read the Prompt back");
        let (read_message, _) = MessageRow::from_message(
            TranscriptPosition {
                row: RowPosition::new(session_id, &stored_session_id, 0),
                transcript_order: 0,
            },
            &message,
        )
        .expect("store the Message")
        .into_message()
        .expect("read the Message back");

        assert_eq!(read_prompt, prompt);
        assert_eq!(read_message, message);
    }

    #[test]
    fn an_answer_a_sidekick_gave_is_read_back_naming_the_sidekick_and_one_stored_before_names_none()
    {
        let session_id = SessionId::new();
        let stored_session_id = session_id.to_string();
        let questionnaire = crate::protocol::Questionnaire {
            id: crate::protocol::QuestionnaireId::new(),
            questions: Vec::new(),
        };
        let answered = Activity::Questionnaire {
            id: ActivityId::new(),
            turn_id: TurnId::new(),
            questionnaire: questionnaire.clone(),
            outcome: crate::protocol::QuestionnaireOutcome::Answered,
            answer: Some(crate::protocol::Answer {
                questions: Vec::new(),
            }),
            author: Some(Author::Sidekick {
                session_id: SessionId::new(),
                title: "Tidy the listing".to_owned(),
            }),
            asked_at: Some(SessionTimestamp(3)),
            settled_at: Some(SessionTimestamp(5)),
        };
        let position = || TranscriptPosition {
            row: RowPosition::new(session_id, &stored_session_id, 0),
            transcript_order: 0,
        };
        let (read, _) = ActivityRow::from_activity(position(), &answered)
            .expect("store the Questionnaire")
            .into_activity()
            .expect("read the Questionnaire back");
        assert_eq!(read, answered);

        let mut row =
            ActivityRow::from_activity(position(), &answered).expect("store the Questionnaire");
        let mut payload: serde_json::Value =
            serde_json::from_str(&row.payload).expect("the payload is JSON");
        payload
            .as_object_mut()
            .expect("the payload is an object")
            .remove("author");
        row.payload = payload.to_string();
        let (read, _) = row
            .into_activity()
            .expect("read the older Questionnaire back");
        assert!(
            matches!(read, Activity::Questionnaire { author: None, .. }),
            "a Questionnaire stored before authors were was answered by the user: {read:?}"
        );
    }
}
