//! Source control facts owned by a Server, independent of Agent Providers.
use super::{ExecutionDirectory, Workspace};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(transparent)]
pub struct WorkspaceId(pub String);

impl WorkspaceId {
    pub fn directory(path: &Path) -> Self {
        Self(identity("directory", path))
    }
}

#[derive(Clone, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(transparent)]
pub struct RepositoryId(pub String);

impl RepositoryId {
    pub fn from_metadata(system: &str, path: &Path) -> Self {
        Self(identity(system, path))
    }
    pub fn workspace_id(&self) -> WorkspaceId {
        WorkspaceId(self.0.clone())
    }
}

#[derive(Clone, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(transparent)]
pub struct CheckoutId(pub String);

impl CheckoutId {
    pub fn from_root(repository: &RepositoryId, root: &Path) -> Self {
        Self(identity(&repository.0, root))
    }
}

fn identity(namespace: &str, path: &Path) -> String {
    let mut hash = blake3::Hasher::new();
    hash.update(namespace.as_bytes());
    hash.update(b"\0");
    hash.update(path.as_os_str().as_encoded_bytes());
    format!("{namespace}:{}", hash.finalize().to_hex())
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(extend("x-unknown-kinds" = "tolerated")))]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum SourceControlAvailability {
    Available,
    NotDetected,
    Unavailable {
        reason: String,
    },
    /// A kind this build does not know, from a side newer than it.
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(extend("x-unknown-kinds" = "tolerated")))]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum SourceControlCapability {
    Available,
    Unsupported {
        reason: String,
    },
    /// A kind this build does not know, from a side newer than it.
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SourceControlCapabilities {
    pub list_checkouts: SourceControlCapability,
    pub create_checkout: SourceControlCapability,
    pub recover_checkout: SourceControlCapability,
    pub remove_checkout: SourceControlCapability,
}

impl SourceControlCapability {
    fn unsupported() -> Self {
        Self::Unsupported {
            reason: "This source control operation is not implemented".to_owned(),
        }
    }
}

impl SourceControlCapabilities {
    pub fn discovery_only() -> Self {
        Self {
            list_checkouts: SourceControlCapability::Available,
            create_checkout: SourceControlCapability::unsupported(),
            recover_checkout: SourceControlCapability::unsupported(),
            remove_checkout: SourceControlCapability::unsupported(),
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(extend("x-unknown-kinds" = "tolerated")))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RepositoryLocation {
    Main {
        root: PathBuf,
    },
    Bare {
        root: PathBuf,
    },
    UnknownMain,
    /// A kind this build does not know, from a side newer than it.
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Repository {
    pub id: RepositoryId,
    pub system: String,
    pub metadata_directory: PathBuf,
    pub location: RepositoryLocation,
    pub availability: SourceControlAvailability,
    pub capabilities: SourceControlCapabilities,
    /// The repository's `origin` remote URL, with any embedded credentials
    /// redacted, when one is configured and has been read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin_url: Option<String>,
}

impl Repository {
    pub fn presentation_path(&self) -> &Path {
        match &self.location {
            RepositoryLocation::Main { root } | RepositoryLocation::Bare { root } => root,
            RepositoryLocation::UnknownMain => &self.metadata_directory,
            RepositoryLocation::Unknown => &self.metadata_directory,
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(extend("x-unknown-kinds" = "tolerated")))]
#[serde(rename_all = "snake_case")]
pub enum CheckoutKind {
    Main,
    Linked,
    /// A kind this build does not know, from a side newer than it.
    #[serde(other)]
    Unknown,
}

/// Identity of one unattended Worktree removal attempt.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(transparent)]
pub struct ReclaimOperationId(pub uuid::Uuid);
impl Default for ReclaimOperationId {
    fn default() -> Self {
        Self(uuid::Uuid::new_v4())
    }
}

/// The durable boundary an observation must have begun after to clear Reclaim.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(extend("x-unknown-kinds" = "tolerated")))]
#[serde(rename_all = "snake_case")]
pub enum CheckoutReclaimPhase {
    Removing,
    Removed,
    /// A kind this build does not know, from a side newer than it.
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct CheckoutReclaim {
    pub operation_id: ReclaimOperationId,
    pub phase: CheckoutReclaimPhase,
    pub reason: String,
}

/// Durable association, not a Session-owned working copy or historical branch.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct CheckoutAssociation {
    /// Latest successful reading for recovery; never a live display value.
    pub recovery_revision: Option<CheckoutRevision>,
    /// Durable unattended-removal state. Only an Available observation begun
    /// after `Removed` may clear it.
    pub reclaim: Option<CheckoutReclaim>,
    pub id: CheckoutId,
    pub repository: RepositoryId,
    pub root: PathBuf,
    pub kind: CheckoutKind,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(extend("x-unknown-kinds" = "tolerated")))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CheckoutRevision {
    Branch {
        name: String,
        commit: Option<String>,
    },
    Detached {
        commit: String,
    },
    /// A kind this build does not know, from a side newer than it.
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct CheckoutSummary {
    pub association: CheckoutAssociation,
    pub revision: Option<CheckoutRevision>,
    pub availability: SourceControlAvailability,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(extend("x-unknown-kinds" = "tolerated")))]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum ExecutionDirectoryStatus {
    Available,
    Unavailable {
        reason: String,
    },
    RequiresWorkingCopy,
    /// A kind this build does not know, from a side newer than it.
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ResolvedWorkspace {
    pub execution_status: ExecutionDirectoryStatus,
    pub workspace: Workspace,
    pub execution_directory: Option<ExecutionDirectory>,
    pub checkout: Option<CheckoutAssociation>,
    pub checkouts: Vec<CheckoutSummary>,
}

impl ResolvedWorkspace {
    pub fn directory(path: PathBuf) -> Self {
        Self {
            execution_status: ExecutionDirectoryStatus::Available,
            workspace: Workspace::directory(path.clone()),
            execution_directory: Some(ExecutionDirectory { path }),
            checkout: None,
            checkouts: Vec::new(),
        }
    }
}

/// Stable working-copy preparation identity; independent of edited Prompt IDs.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(transparent)]
pub struct PreparationId(pub uuid::Uuid);
impl Default for PreparationId {
    fn default() -> Self {
        Self(uuid::Uuid::new_v4())
    }
}

/// The first Prompt a Worktree is being prepared for, as its composer bound
/// it. The owning Server names the Managed Worktree from this text, leaving out
/// the markers of its bound Skill Invocations and the labels of its
/// Attachments; an unbound `$token` or `[Image 1]` is text.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PreparationPrompt {
    pub text: String,
    pub skill_invocations: Vec<super::SkillInvocation>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<super::AttachmentBinding>,
    /// The issues the Session about to begin is started from, whose keys
    /// and titles the Worktree is named from beside the Prompt (ADR-0110).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub linked_issues: Vec<super::IssueLinkRequest>,
    /// The pull requests it is started from, named the same way.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub linked_pull_requests: Vec<super::SessionPullRequestLink>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PrepareCheckoutRequest {
    pub id: PreparationId,
    pub source: ExecutionDirectory,
    pub prompt: PreparationPrompt,
    pub provider: super::ProviderId,
    /// The identity the Session begun in the prepared Worktree is to have,
    /// where whoever prepares it chose one; absent, the Server chooses. A
    /// preparation already recorded keeps the one it was recorded with.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub intended_session: Option<super::SessionId>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PreparedCheckout {
    pub id: PreparationId,
    /// When this durable preparation intent was first persisted.
    pub persisted_at: super::SessionTimestamp,
    pub source: ExecutionDirectory,
    pub repository: Repository,
    pub destination: ExecutionDirectory,
    /// Adapter-owned creation facts (Git uses a branch and immutable commit).
    pub plan: CheckoutPreparationPlan,
    pub checkout_created: bool,
    pub ready: bool,
    pub intended_session: super::SessionId,
    pub admitted_session: Option<super::SessionId>,
    /// Whether no Session begins in it on a first Prompt of its own: it was
    /// made for a Session already standing to Move into, or for a brokered
    /// Subagent its delegating Agent named it for. No Session takes
    /// `intended_session` then, and none has a Prompt waiting on it;
    /// `admitted_session` names the Session Moving, once the Worktree stands
    /// whole. Spelled `for_move` on the wire, as it was before a Subagent
    /// could be spawned into one.
    #[serde(
        rename = "for_move",
        default,
        skip_serializing_if = "std::ops::Not::not"
    )]
    pub begins_no_session: bool,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PrepareCheckoutResult {
    pub preparation: PreparedCheckout,
    pub location: Option<ResolvedWorkspace>,
    pub error: Option<String>,
}

/// Concrete adapter plans can evolve independently of shared preparation state.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(extend("x-unknown-kinds" = "tolerated")))]
#[serde(tag = "system", rename_all = "snake_case")]
pub enum CheckoutPreparationPlan {
    Git {
        branch: String,
        source_commit: String,
        /// Exact local branch the source checkout named while this plan was made.
        /// Detached and legacy plans have no branch provenance and are retained.
        /// Left out where absent: a preparation's ownership token hashes its
        /// plan as serialized, and Git already holds the tokens of plans
        /// persisted before they named a source branch.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        source_branch: Option<String>,
    },
    /// A kind this build does not know, from a side newer than it.
    #[serde(other)]
    Unknown,
}

impl CheckoutPreparationPlan {
    /// The branch this plan creates, for source control systems that have
    /// branches.
    pub fn branch(&self) -> Option<&str> {
        match self {
            Self::Git { branch, .. } => Some(branch),
            Self::Unknown => None,
        }
    }
}

/// Owning-Server validation/recreation result for a retained working copy.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct CheckoutRecovery {
    pub checkout: CheckoutAssociation,
    pub recreated: bool,
}

/// Read-only removal facts, revalidated by the owning Server on confirmation.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct CheckoutRemovalInspection {
    pub checkout: CheckoutSummary,
    pub tracked: Vec<String>,
    pub untracked: Vec<String>,
    pub ignored: Vec<String>,
    pub lock: Option<String>,
    pub initialized_submodules: Vec<String>,
}
impl CheckoutRemovalInspection {
    pub fn requires_force(&self) -> bool {
        !self.tracked.is_empty()
            || !self.untracked.is_empty()
            || self.lock.is_some()
            || !self.initialized_submodules.is_empty()
    }
}
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct CheckoutRemovalTarget {
    pub repository: Repository,
    pub checkout: CheckoutAssociation,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(extend("x-unknown-kinds" = "tolerated")))]
#[serde(rename_all = "snake_case")]
pub enum CheckoutBranchOutcome {
    Deleted,
    Retained,
    /// A kind this build does not know, from a side newer than it.
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct CheckoutRemovalPreview {
    pub target: CheckoutRemovalTarget,
    pub inspection: CheckoutRemovalInspection,
    pub branch_outcome: CheckoutBranchOutcome,
    pub affected_sessions: usize,
    pub working_sessions: usize,
    /// How many of the affected Sessions a pending Move has bound for this
    /// Worktree, wherever they work now. Each blocks removal as a Session
    /// Working here does.
    #[serde(default)]
    pub pending_moves: usize,
}
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct RemoveCheckoutRequest {
    pub preview: CheckoutRemovalPreview,
    pub force: bool,
}
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct RemoveCheckoutResult {
    pub preview: CheckoutRemovalPreview,
    pub removed: bool,
    pub error: Option<String>,
}
