//! Writing native GitHub issue relationships (parent/child hierarchy,
//! sibling order, and blocking dependencies) with up-front validation,
//! idempotent no-ops, and fail-fast partial-failure reporting.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Value, json};

use super::{Asking, Coordinates, GitHubIssues, Pages, parse, planning::Rejections};
use crate::{
    forge::{ForgeHost, hygiene},
    issues::IssueError,
    protocol::{
        CreateIssueRelationships, IssueChildOrder, IssueErrorKind, IssueParentChange, IssueRef,
        IssueRelationships, IssueTrackerKind, UpdateIssueRelationships,
    },
};

const PARENT_STATE_QUERY: &str = "query IssueParentState($owner: String!, $name: String!, $number: Int!) { \
     repository(owner: $owner, name: $name) { issue(number: $number) { \
     parent { id number repository { nameWithOwner } } } } }";

const BLOCKED_BY_IDS_QUERY: &str = "query IssueBlockedByIds($owner: String!, $name: String!, $number: Int!, $after: String) { \
     repository(owner: $owner, name: $name) { issue(number: $number) { \
     blockedBy(first: 100, after: $after) { pageInfo { hasNextPage endCursor } \
     nodes { id } } } } }";

const CHILDREN_IDS_QUERY: &str = "query IssueChildrenIds($parent: ID!, $after: String) { \
     node(id: $parent) { ... on Issue { subIssues(first: 100, after: $after) { \
     pageInfo { hasNextPage endCursor } nodes { id } } } } }";

const ADD_SUB_ISSUE: &str = "mutation AddSubIssue($parent: ID!, $child: ID!, $replace: Boolean!) { \
     addSubIssue(input: { issueId: $parent, subIssueId: $child, replaceParent: $replace }) { \
     issue { id } subIssue { id } } }";

const REMOVE_SUB_ISSUE: &str = "mutation RemoveSubIssue($parent: ID!, $child: ID!) { \
     removeSubIssue(input: { issueId: $parent, subIssueId: $child }) { \
     issue { id } subIssue { id } } }";

const REPRIORITIZE_BEFORE: &str = "mutation ReprioritizeSubIssue($parent: ID!, $child: ID!, $before: ID!) { \
     reprioritizeSubIssue(input: { issueId: $parent, subIssueId: $child, beforeId: $before }) { \
     issue { id } subIssue { id } } }";

const REPRIORITIZE_AFTER: &str = "mutation ReprioritizeSubIssue($parent: ID!, $child: ID!, $after: ID!) { \
     reprioritizeSubIssue(input: { issueId: $parent, subIssueId: $child, afterId: $after }) { \
     issue { id } subIssue { id } } }";

const ADD_BLOCKED_BY: &str = "mutation AddBlockedBy($issue: ID!, $blocker: ID!) { \
     addBlockedBy(input: { issueId: $issue, blockingIssueId: $blocker }) { \
     issue { id } blockingIssue { id } } }";

const REMOVE_BLOCKED_BY: &str = "mutation RemoveBlockedBy($issue: ID!, $blocker: ID!) { \
     removeBlockedBy(input: { issueId: $issue, blockingIssueId: $blocker }) { \
     issue { id } blockingIssue { id } } }";

const SUB_ISSUES_UNSUPPORTED: &str = "This GitHub host does not support sub-issues.";
const DEPENDENCIES_UNSUPPORTED: &str =
    "This GitHub host does not support native issue dependencies.";

/// The host and repository (`owner/name`, lower-cased) an issue lives in or
/// will be filed in.
pub(super) struct IssueRepo<'a> {
    pub(super) host: &'a ForgeHost,
    pub(super) repository: String,
}

impl<'a> IssueRepo<'a> {
    pub(super) fn of(coordinates: &'a Coordinates) -> Self {
        Self {
            host: &coordinates.host,
            repository: coordinates.repository(),
        }
    }
}

/// An issue verified via GraphQL (not a pull request, still in its named
/// repository), paired with its compact human-readable label.
#[derive(Clone, Debug)]
pub(super) struct VerifiedIssue {
    id: String,
    label: String,
}

/// One verified relationship mutation ready to execute in deterministic order.
#[derive(Debug)]
pub(super) enum RelationshipStep {
    AddParent {
        parent: VerifiedIssue,
        replace_parent: bool,
    },
    RemoveParent {
        parent: VerifiedIssue,
    },
    ReorderBefore {
        parent_id: String,
        anchor_id: String,
        description: String,
    },
    ReorderAfter {
        parent_id: String,
        anchor_id: String,
        description: String,
    },
    RemoveBlocker {
        blocker: VerifiedIssue,
    },
    AddBlocker {
        blocker: VerifiedIssue,
    },
}

impl RelationshipStep {
    pub(super) fn describe(&self) -> String {
        match self {
            Self::AddParent { parent, .. } => format!("set parent to {}", parent.label),
            Self::RemoveParent { parent } => format!("clear parent {}", parent.label),
            Self::ReorderBefore { description, .. } | Self::ReorderAfter { description, .. } => {
                description.clone()
            }
            Self::RemoveBlocker { blocker } => format!("remove blocker {}", blocker.label),
            Self::AddBlocker { blocker } => format!("add blocker {}", blocker.label),
        }
    }
}

fn label_of(target_repo: &str, coordinates: &Coordinates) -> String {
    let repo = coordinates.repository();
    if repo == target_repo {
        format!("#{}", coordinates.number)
    } else {
        format!("{repo}#{}", coordinates.number)
    }
}

fn parent_label(target_repo: &str, parent: &Value) -> String {
    let number = parent["number"].as_u64().unwrap_or_default();
    let repo = parse::text(&parent["repository"]["nameWithOwner"]).to_ascii_lowercase();
    if repo.is_empty() || repo == target_repo {
        format!("#{number}")
    } else {
        format!("{repo}#{number}")
    }
}

fn is_schema_error_code(code: Option<&str>) -> bool {
    matches!(
        code,
        Some("undefinedField" | "argumentNotAccepted" | "undefinedType")
    )
}

/// Parses a GraphQL mutation answer's `errors` array. GitHub returns
/// `{"data": {"<field>": null}, "errors": [...]}` for refused mutations, so
/// mutations must inspect `errors` before trusting a non-null `data` object.
fn mutation_error(errors: &[Value], unsupported_message: &str) -> IssueError {
    let first = errors.first().cloned().unwrap_or(Value::Null);
    let code = first
        .get("extensions")
        .and_then(|ext| ext.get("code"))
        .and_then(Value::as_str);
    if is_schema_error_code(code) {
        return IssueError::new(IssueErrorKind::UnsupportedFeature, unsupported_message);
    }
    let joined = errors
        .iter()
        .filter_map(|error| error.get("message").and_then(Value::as_str))
        .collect::<Vec<_>>()
        .join("; ");
    let message = hygiene::refusal(if joined.is_empty() {
        "the host refused the relationship change"
    } else {
        &joined
    });
    let kind = match first.get("type").and_then(Value::as_str) {
        Some("NOT_FOUND") => IssueErrorKind::NotFound,
        Some("FORBIDDEN") => IssueErrorKind::Forbidden,
        Some("USER_ERROR" | "UNPROCESSABLE") => IssueErrorKind::InvalidInput,
        _ => IssueErrorKind::UpstreamUnavailable,
    };
    IssueError::new(kind, message)
}

impl GitHubIssues {
    async fn graphql_guarded(
        &self,
        asking: &Asking,
        rejections: &Rejections,
        unsupported_message: &str,
        query: &str,
        variables: Value,
    ) -> Result<Value, IssueError> {
        let key = (
            asking.host.as_str().to_owned(),
            asking.credential.fingerprint().to_owned(),
        );
        if rejections.rejected(&key, self.inner.clock.now()) {
            return Err(IssueError::new(
                IssueErrorKind::UnsupportedFeature,
                unsupported_message,
            ));
        }
        match self.graphql(asking, query, variables).await {
            Err(error) if error.kind == IssueErrorKind::UnsupportedFeature => {
                rejections.reject(key, self.inner.clock.now());
                Err(IssueError::new(
                    IssueErrorKind::UnsupportedFeature,
                    unsupported_message,
                ))
            }
            answer => answer,
        }
    }

    async fn graphql_hierarchy(
        &self,
        asking: &Asking,
        query: &str,
        variables: Value,
    ) -> Result<Value, IssueError> {
        self.graphql_guarded(
            asking,
            &self.inner.hierarchy,
            SUB_ISSUES_UNSUPPORTED,
            query,
            variables,
        )
        .await
    }

    async fn graphql_dependencies(
        &self,
        asking: &Asking,
        query: &str,
        variables: Value,
    ) -> Result<Value, IssueError> {
        self.graphql_guarded(
            asking,
            &self.inner.dependencies,
            DEPENDENCIES_UNSUPPORTED,
            query,
            variables,
        )
        .await
    }

    /// Runs a GraphQL mutation, refusing whenever `errors` is non-empty or
    /// `data[field]` is null (even when `data` itself is a non-null JSON
    /// object).
    async fn mutate_graphql(
        &self,
        asking: &Asking,
        rejections: &Rejections,
        unsupported_message: &str,
        mutation: &str,
        field: &str,
        variables: Value,
    ) -> Result<(), IssueError> {
        let key = (
            asking.host.as_str().to_owned(),
            asking.credential.fingerprint().to_owned(),
        );
        if rejections.rejected(&key, self.inner.clock.now()) {
            return Err(IssueError::new(
                IssueErrorKind::UnsupportedFeature,
                unsupported_message,
            ));
        }
        let response = self
            .forge()
            .call(asking.graphql(mutation, variables))
            .await?;
        let payload = response.json::<Value>()?;
        if let Some(errors) = payload.get("errors").and_then(Value::as_array)
            && !errors.is_empty()
        {
            let error = mutation_error(errors, unsupported_message);
            if error.kind == IssueErrorKind::UnsupportedFeature {
                rejections.reject(key, self.inner.clock.now());
            }
            return Err(error);
        }
        if payload["data"][field].is_null() {
            return Err(IssueError::new(
                IssueErrorKind::UpstreamUnavailable,
                "GitHub did not confirm the relationship change",
            ));
        }
        Ok(())
    }

    async fn guard_related(
        &self,
        asking: &Asking,
        origin: &IssueRepo<'_>,
        related: &IssueRef,
    ) -> Result<VerifiedIssue, IssueError> {
        let coordinates = Coordinates::of(related)?;
        if coordinates.host != *origin.host {
            return Err(IssueError::new(
                IssueErrorKind::InvalidInput,
                "related issues must live on the same GitHub host",
            ));
        }
        let id = self.guard_write(asking, &coordinates).await?;
        let label = label_of(&origin.repository, &coordinates);
        Ok(VerifiedIssue { id, label })
    }

    async fn current_parent_node(
        &self,
        asking: &Asking,
        target: &Coordinates,
    ) -> Result<Option<Value>, IssueError> {
        let data = self
            .graphql_hierarchy(asking, PARENT_STATE_QUERY, target.variables())
            .await?;
        let parent = &data["repository"]["issue"]["parent"];
        if parent.is_null() {
            return Ok(None);
        }
        Ok(Some(parent.clone()))
    }

    /// Reads the issue's current parent as a protocol [`IssueRef`] so
    /// [`crate::issues::IssueTrackers`] can enforce write containment on the
    /// parent's scope before detaching or reordering.
    pub(super) async fn current_parent_ref(
        &self,
        asking: &Asking,
        target: &Coordinates,
    ) -> Result<Option<IssueRef>, IssueError> {
        let Some(parent) = self.current_parent_node(asking, target).await? else {
            return Ok(None);
        };
        let Some(number) = parent["number"].as_u64() else {
            return Ok(None);
        };
        let scope = parse::text(&parent["repository"]["nameWithOwner"]).to_ascii_lowercase();
        if scope.is_empty() {
            return Ok(None);
        }
        Ok(Some(IssueRef {
            tracker: IssueTrackerKind::GitHub,
            host: asking.host.as_str().to_owned(),
            site: String::new(),
            scope,
            key: number.to_string(),
            connection_id: None,
        }))
    }

    async fn current_parent(
        &self,
        asking: &Asking,
        target: &Coordinates,
    ) -> Result<Option<VerifiedIssue>, IssueError> {
        let Some(parent) = self.current_parent_node(asking, target).await? else {
            return Ok(None);
        };
        let id = parse::text(&parent["id"]);
        if id.is_empty() {
            return Ok(None);
        }
        Ok(Some(VerifiedIssue {
            id,
            label: parent_label(&target.repository(), &parent),
        }))
    }

    async fn current_blocker_ids(
        &self,
        asking: &Asking,
        target: &Coordinates,
    ) -> Result<BTreeSet<String>, IssueError> {
        let mut variables = target.variables();
        variables["after"] = Value::Null;
        let data = self
            .graphql_dependencies(asking, BLOCKED_BY_IDS_QUERY, variables)
            .await?;
        let first = &data["repository"]["issue"]["blockedBy"];
        let nodes = self
            .drain(
                asking,
                first,
                Pages {
                    query: BLOCKED_BY_IDS_QUERY,
                    variables: &target.variables(),
                    pointer: "/repository/issue/blockedBy",
                },
            )
            .await?;
        Ok(nodes
            .iter()
            .filter_map(|node| parse::optional_text(&node["id"]))
            .collect())
    }

    async fn parent_child_ids(
        &self,
        asking: &Asking,
        parent_id: &str,
    ) -> Result<Vec<String>, IssueError> {
        let base = json!({ "parent": parent_id });
        let mut variables = base.clone();
        variables["after"] = Value::Null;
        let data = self
            .graphql_hierarchy(asking, CHILDREN_IDS_QUERY, variables)
            .await?;
        let first = &data["node"]["subIssues"];
        let nodes = self
            .drain(
                asking,
                first,
                Pages {
                    query: CHILDREN_IDS_QUERY,
                    variables: &base,
                    pointer: "/node/subIssues",
                },
            )
            .await?;
        Ok(nodes
            .iter()
            .filter_map(|node| parse::optional_text(&node["id"]))
            .collect())
    }

    async fn plan_child_order(
        &self,
        asking: &Asking,
        origin: &IssueRepo<'_>,
        child_id: Option<&str>,
        parent: &VerifiedIssue,
        order: &IssueChildOrder,
    ) -> Result<Option<RelationshipStep>, IssueError> {
        let children = self.parent_child_ids(asking, &parent.id).await?;
        let child_pos = child_id.and_then(|id| children.iter().position(|entry| entry == id));
        match order {
            IssueChildOrder::Before { sibling } | IssueChildOrder::After { sibling } => {
                let is_before = matches!(order, IssueChildOrder::Before { .. });
                let anchor = self.guard_related(asking, origin, sibling).await?;
                let Some(sibling_pos) = children.iter().position(|entry| entry == &anchor.id)
                else {
                    return Err(IssueError::new(
                        IssueErrorKind::InvalidInput,
                        format!("{} is not a child of {}", anchor.label, parent.label),
                    ));
                };
                let already_placed = if is_before {
                    child_pos.is_some_and(|pos| pos + 1 == sibling_pos)
                } else {
                    child_pos.is_some_and(|pos| sibling_pos + 1 == pos)
                };
                if already_placed {
                    return Ok(None);
                }
                Ok(Some(if is_before {
                    RelationshipStep::ReorderBefore {
                        parent_id: parent.id.clone(),
                        anchor_id: anchor.id,
                        description: format!("place before {}", anchor.label),
                    }
                } else {
                    RelationshipStep::ReorderAfter {
                        parent_id: parent.id.clone(),
                        anchor_id: anchor.id,
                        description: format!("place after {}", anchor.label),
                    }
                }))
            }
            IssueChildOrder::First => {
                let Some(first_id) = children.first() else {
                    return Ok(None);
                };
                if child_id == Some(first_id.as_str()) {
                    return Ok(None);
                }
                Ok(Some(RelationshipStep::ReorderBefore {
                    parent_id: parent.id.clone(),
                    anchor_id: first_id.clone(),
                    description: "move to first child".to_owned(),
                }))
            }
            IssueChildOrder::Last => {
                let Some(last_id) = children.last() else {
                    return Ok(None);
                };
                if child_id == Some(last_id.as_str()) {
                    return Ok(None);
                }
                Ok(Some(RelationshipStep::ReorderAfter {
                    parent_id: parent.id.clone(),
                    anchor_id: last_id.clone(),
                    description: "move to last child".to_owned(),
                }))
            }
            IssueChildOrder::Unknown => Err(IssueError::new(
                IssueErrorKind::InvalidInput,
                "this server does not know that child ordering",
            )),
        }
    }

    /// Pre-flight validates every relationship target before an issue is filed
    /// and builds the exact sequence of mutations to attach once it exists.
    pub(super) async fn plan_create_relationships(
        &self,
        asking: &Asking,
        origin: &IssueRepo<'_>,
        relationships: &CreateIssueRelationships,
    ) -> Result<Vec<RelationshipStep>, IssueError> {
        let mut steps = Vec::new();
        if let Some(parent) = &relationships.parent {
            let parent = self.guard_related(asking, origin, parent).await?;
            steps.push(RelationshipStep::AddParent {
                parent: parent.clone(),
                replace_parent: false,
            });
            if let Some(order) = &relationships.child_order
                && let Some(step) = self
                    .plan_child_order(asking, origin, None, &parent, order)
                    .await?
            {
                steps.push(step);
            }
        } else if relationships.child_order.is_some() {
            return Err(IssueError::new(
                IssueErrorKind::InvalidInput,
                "child ordering requires a parent issue",
            ));
        }
        for blocker in &relationships.blocked_by {
            let blocker = self.guard_related(asking, origin, blocker).await?;
            steps.push(RelationshipStep::AddBlocker { blocker });
        }
        Ok(steps)
    }

    /// Pre-flight validates every relationship target and builds the exact
    /// sequence of mutations needed for an `update` call.
    pub(super) async fn plan_update_relationships(
        &self,
        asking: &Asking,
        target: &Coordinates,
        child_id: &str,
        relationships: &UpdateIssueRelationships,
    ) -> Result<Vec<RelationshipStep>, IssueError> {
        let mut steps = Vec::new();
        let origin = IssueRepo::of(target);
        let mut effective_parent: Option<VerifiedIssue> = None;

        if relationships.parent.is_some() || relationships.child_order.is_some() {
            let current = self.current_parent(asking, target).await?;
            match &relationships.parent {
                Some(IssueParentChange::Set {
                    parent,
                    replace_parent,
                }) => {
                    let parent = self.guard_related(asking, &origin, parent).await?;
                    match current {
                        Some(existing) if existing.id == parent.id => {
                            // Already under this parent: idempotent no-op.
                        }
                        Some(existing) if !replace_parent => {
                            return Err(IssueError::new(
                                IssueErrorKind::InvalidInput,
                                format!(
                                    "{}#{} already has parent {}; pass `replace_parent: true` to \
                                     move it to {}, or clear its parent first",
                                    origin.repository, target.number, existing.label, parent.label
                                ),
                            ));
                        }
                        _ => {
                            steps.push(RelationshipStep::AddParent {
                                parent: parent.clone(),
                                replace_parent: *replace_parent,
                            });
                        }
                    }
                    effective_parent = Some(parent);
                }
                Some(IssueParentChange::Clear) => {
                    if let Some(existing) = current {
                        steps.push(RelationshipStep::RemoveParent { parent: existing });
                    }
                }
                Some(IssueParentChange::Unknown) => {
                    return Err(IssueError::new(
                        IssueErrorKind::InvalidInput,
                        "this server does not know that parent change",
                    ));
                }
                None => {
                    effective_parent = current;
                }
            }
        }

        if let Some(order) = &relationships.child_order {
            let Some(parent) = effective_parent else {
                return Err(IssueError::new(
                    IssueErrorKind::InvalidInput,
                    format!(
                        "{}#{} has no parent, so it cannot be reordered among siblings",
                        origin.repository, target.number
                    ),
                ));
            };
            if let Some(step) = self
                .plan_child_order(asking, &origin, Some(child_id), &parent, order)
                .await?
            {
                steps.push(step);
            }
        }

        if !relationships.remove_blocked_by.is_empty() || !relationships.add_blocked_by.is_empty() {
            let mut to_remove = Vec::with_capacity(relationships.remove_blocked_by.len());
            for blocker in &relationships.remove_blocked_by {
                to_remove.push(self.guard_related(asking, &origin, blocker).await?);
            }
            let mut to_add = Vec::with_capacity(relationships.add_blocked_by.len());
            for blocker in &relationships.add_blocked_by {
                to_add.push(self.guard_related(asking, &origin, blocker).await?);
            }
            let existing = self.current_blocker_ids(asking, target).await?;
            for blocker in to_remove {
                if existing.contains(&blocker.id) {
                    steps.push(RelationshipStep::RemoveBlocker { blocker });
                }
            }
            for blocker in to_add {
                if !existing.contains(&blocker.id) {
                    steps.push(RelationshipStep::AddBlocker { blocker });
                }
            }
        }

        Ok(steps)
    }

    async fn run_relationship_step(
        &self,
        asking: &Asking,
        child_id: &str,
        step: &RelationshipStep,
    ) -> Result<(), IssueError> {
        match step {
            RelationshipStep::AddParent {
                parent,
                replace_parent,
            } => {
                self.mutate_graphql(
                    asking,
                    &self.inner.hierarchy,
                    SUB_ISSUES_UNSUPPORTED,
                    ADD_SUB_ISSUE,
                    "addSubIssue",
                    json!({
                        "parent": parent.id,
                        "child": child_id,
                        "replace": replace_parent,
                    }),
                )
                .await
            }
            RelationshipStep::RemoveParent { parent } => {
                self.mutate_graphql(
                    asking,
                    &self.inner.hierarchy,
                    SUB_ISSUES_UNSUPPORTED,
                    REMOVE_SUB_ISSUE,
                    "removeSubIssue",
                    json!({ "parent": parent.id, "child": child_id }),
                )
                .await
            }
            RelationshipStep::ReorderBefore {
                parent_id,
                anchor_id,
                ..
            } => {
                self.mutate_graphql(
                    asking,
                    &self.inner.hierarchy,
                    SUB_ISSUES_UNSUPPORTED,
                    REPRIORITIZE_BEFORE,
                    "reprioritizeSubIssue",
                    json!({ "parent": parent_id, "child": child_id, "before": anchor_id }),
                )
                .await
            }
            RelationshipStep::ReorderAfter {
                parent_id,
                anchor_id,
                ..
            } => {
                self.mutate_graphql(
                    asking,
                    &self.inner.hierarchy,
                    SUB_ISSUES_UNSUPPORTED,
                    REPRIORITIZE_AFTER,
                    "reprioritizeSubIssue",
                    json!({ "parent": parent_id, "child": child_id, "after": anchor_id }),
                )
                .await
            }
            RelationshipStep::RemoveBlocker { blocker } => {
                self.mutate_graphql(
                    asking,
                    &self.inner.dependencies,
                    DEPENDENCIES_UNSUPPORTED,
                    REMOVE_BLOCKED_BY,
                    "removeBlockedBy",
                    json!({ "issue": child_id, "blocker": blocker.id }),
                )
                .await
            }
            RelationshipStep::AddBlocker { blocker } => {
                self.mutate_graphql(
                    asking,
                    &self.inner.dependencies,
                    DEPENDENCIES_UNSUPPORTED,
                    ADD_BLOCKED_BY,
                    "addBlockedBy",
                    json!({ "issue": child_id, "blocker": blocker.id }),
                )
                .await
            }
        }
    }

    /// Executes `steps` fail-fast in order, invalidating caches after every
    /// mutation attempt (even a failed one, which may have landed before a
    /// timeout). If a step fails, the returned error explicitly names what
    /// landed, what failed, and what remained unapplied.
    pub(super) async fn apply_relationship_steps(
        &self,
        asking: &Asking,
        target: &Coordinates,
        issue_id: &str,
        steps: &[RelationshipStep],
        mut landed: Vec<String>,
    ) -> Result<(), IssueError> {
        for (index, step) in steps.iter().enumerate() {
            let result = self.run_relationship_step(asking, issue_id, step).await;
            self.forget_issue(asking, target);
            match result {
                Ok(()) => landed.push(step.describe()),
                Err(error) => {
                    let remaining: Vec<_> = steps[index + 1..]
                        .iter()
                        .map(RelationshipStep::describe)
                        .collect();
                    let message = format_partial_failure(
                        &landed,
                        &step.describe(),
                        &error.message,
                        &remaining,
                    );
                    return Err(IssueError::new(error.kind, message));
                }
            }
        }
        Ok(())
    }

    /// Reads back fresh relationships after a relationship write (skipping
    /// children, which are not edited here), capturing any read-back failure
    /// inside `IssueRelationships::error` so a landed write is never reported
    /// as failed.
    pub(super) async fn fresh_relationships(
        &self,
        asking: &Asking,
        target: &Coordinates,
    ) -> IssueRelationships {
        self.read_relationships_with_children(asking, target, &BTreeMap::new(), false)
            .await
            .unwrap_or_else(|error| IssueRelationships {
                error: Some(Box::new(error.kind)),
                ..Default::default()
            })
    }
}

pub(super) fn format_partial_failure(
    landed: &[String],
    failed_action: &str,
    reason: &str,
    remaining: &[String],
) -> String {
    let mut parts = Vec::new();
    if !landed.is_empty() {
        parts.push(format!("Already applied: {}.", landed.join(", ")));
    }
    parts.push(format!("Failed to {failed_action}: {reason}"));
    if !remaining.is_empty() {
        parts.push(format!("Not attempted: {}.", remaining.join(", ")));
    }
    parts.join(" ")
}
