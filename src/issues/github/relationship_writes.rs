//! Writing native GitHub issue relationships (parent/child hierarchy,
//! sibling order, and blocking dependencies) with up-front validation,
//! idempotent no-ops, and fail-fast partial-failure reporting.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Value, json};

use super::{Asking, Coordinates, GitHubIssues, Pages, parse, planning::Rejections};
use crate::{
    issues::IssueError,
    protocol::{
        CreateIssueRelationships, IssueChildOrder, IssueErrorKind, IssueParentChange, IssueRef,
        IssueRelationships, UpdateIssueRelationships,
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

/// One verified relationship mutation ready to execute in deterministic order.
#[derive(Debug)]
pub(super) enum RelationshipStep {
    AddParent {
        parent_id: String,
        parent_label: String,
        replace_parent: bool,
    },
    RemoveParent {
        parent_id: String,
        parent_label: String,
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
        blocker_id: String,
        blocker_label: String,
    },
    AddBlocker {
        blocker_id: String,
        blocker_label: String,
    },
}

impl RelationshipStep {
    fn describe(&self) -> String {
        match self {
            Self::AddParent { parent_label, .. } => format!("set parent to {parent_label}"),
            Self::RemoveParent { parent_label, .. } => {
                format!("clear parent {parent_label}")
            }
            Self::ReorderBefore { description, .. } | Self::ReorderAfter { description, .. } => {
                description.clone()
            }
            Self::RemoveBlocker { blocker_label, .. } => {
                format!("remove blocker {blocker_label}")
            }
            Self::AddBlocker { blocker_label, .. } => {
                format!("add blocker {blocker_label}")
            }
        }
    }
}

/// Verified current parent of an issue.
struct CurrentParent {
    id: String,
    label: String,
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
            "This GitHub host does not support sub-issues.",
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
            "This GitHub host does not support native issue dependencies.",
            query,
            variables,
        )
        .await
    }

    async fn guard_related(
        &self,
        asking: &Asking,
        target: &Coordinates,
        related: &IssueRef,
    ) -> Result<(Coordinates, String, String), IssueError> {
        let coordinates = Coordinates::of(related)?;
        if coordinates.host != target.host {
            return Err(IssueError::new(
                IssueErrorKind::InvalidInput,
                "related issues must live on the same GitHub host",
            ));
        }
        let id = self.guard_write(asking, &coordinates).await?;
        let label = label_of(&target.repository(), &coordinates);
        Ok((coordinates, id, label))
    }

    async fn current_parent(
        &self,
        asking: &Asking,
        target: &Coordinates,
    ) -> Result<Option<CurrentParent>, IssueError> {
        let data = self
            .graphql_hierarchy(asking, PARENT_STATE_QUERY, target.variables())
            .await?;
        let parent = &data["repository"]["issue"]["parent"];
        if parent.is_null() {
            return Ok(None);
        }
        let id = parse::text(&parent["id"]);
        if id.is_empty() {
            return Ok(None);
        }
        Ok(Some(CurrentParent {
            id,
            label: parent_label(&target.repository(), parent),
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

    pub(super) async fn plan_child_order(
        &self,
        asking: &Asking,
        target: &Coordinates,
        child_id: Option<&str>,
        parent_id: &str,
        parent_label: &str,
        order: &IssueChildOrder,
    ) -> Result<Option<RelationshipStep>, IssueError> {
        let children = self.parent_child_ids(asking, parent_id).await?;
        let child_pos = child_id.and_then(|id| children.iter().position(|entry| entry == id));
        match order {
            IssueChildOrder::Before { sibling } => {
                let (_, sibling_id, sibling_label) =
                    self.guard_related(asking, target, sibling).await?;
                let Some(sibling_pos) = children.iter().position(|entry| entry == &sibling_id)
                else {
                    return Err(IssueError::new(
                        IssueErrorKind::InvalidInput,
                        format!("{sibling_label} is not a child of {parent_label}"),
                    ));
                };
                if child_pos.is_some_and(|pos| pos + 1 == sibling_pos) {
                    return Ok(None);
                }
                Ok(Some(RelationshipStep::ReorderBefore {
                    parent_id: parent_id.to_owned(),
                    anchor_id: sibling_id,
                    description: format!("place before {sibling_label}"),
                }))
            }
            IssueChildOrder::After { sibling } => {
                let (_, sibling_id, sibling_label) =
                    self.guard_related(asking, target, sibling).await?;
                let Some(sibling_pos) = children.iter().position(|entry| entry == &sibling_id)
                else {
                    return Err(IssueError::new(
                        IssueErrorKind::InvalidInput,
                        format!("{sibling_label} is not a child of {parent_label}"),
                    ));
                };
                if child_pos.is_some_and(|pos| sibling_pos + 1 == pos) {
                    return Ok(None);
                }
                Ok(Some(RelationshipStep::ReorderAfter {
                    parent_id: parent_id.to_owned(),
                    anchor_id: sibling_id,
                    description: format!("place after {sibling_label}"),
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
                    parent_id: parent_id.to_owned(),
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
                    parent_id: parent_id.to_owned(),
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
        scope_coords: &Coordinates,
        relationships: &CreateIssueRelationships,
    ) -> Result<Vec<RelationshipStep>, IssueError> {
        let mut steps = Vec::new();
        if let Some(parent) = &relationships.parent {
            let (_, parent_id, parent_label) =
                self.guard_related(asking, scope_coords, parent).await?;
            steps.push(RelationshipStep::AddParent {
                parent_id: parent_id.clone(),
                parent_label: parent_label.clone(),
                replace_parent: false,
            });
            if let Some(order) = &relationships.child_order
                && let Some(step) = self
                    .plan_child_order(asking, scope_coords, None, &parent_id, &parent_label, order)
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
            let (_, blocker_id, blocker_label) =
                self.guard_related(asking, scope_coords, blocker).await?;
            steps.push(RelationshipStep::AddBlocker {
                blocker_id,
                blocker_label,
            });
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
        let target_repo = target.repository();
        let mut effective_parent: Option<CurrentParent> = None;

        if relationships.parent.is_some() || relationships.child_order.is_some() {
            let current = self.current_parent(asking, target).await?;
            match &relationships.parent {
                Some(IssueParentChange::Set {
                    parent,
                    replace_parent,
                }) => {
                    let (_, parent_id, label) = self.guard_related(asking, target, parent).await?;
                    match current {
                        Some(existing) if existing.id == parent_id => {
                            // Already under this parent: idempotent no-op.
                        }
                        Some(existing) if !replace_parent => {
                            return Err(IssueError::new(
                                IssueErrorKind::InvalidInput,
                                format!(
                                    "{target_repo}#{} already has parent {}; pass \
                                     `replace_parent: true` to move it to {label}, or clear its \
                                     parent first",
                                    target.number, existing.label
                                ),
                            ));
                        }
                        _ => {
                            steps.push(RelationshipStep::AddParent {
                                parent_id: parent_id.clone(),
                                parent_label: label.clone(),
                                replace_parent: *replace_parent,
                            });
                        }
                    }
                    effective_parent = Some(CurrentParent {
                        id: parent_id,
                        label,
                    });
                }
                Some(IssueParentChange::Clear) => {
                    if let Some(existing) = current {
                        steps.push(RelationshipStep::RemoveParent {
                            parent_id: existing.id,
                            parent_label: existing.label,
                        });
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
                        "{target_repo}#{} has no parent, so it cannot be reordered among siblings",
                        target.number
                    ),
                ));
            };
            if let Some(step) = self
                .plan_child_order(
                    asking,
                    target,
                    Some(child_id),
                    &parent.id,
                    &parent.label,
                    order,
                )
                .await?
            {
                steps.push(step);
            }
        }

        if !relationships.remove_blocked_by.is_empty() || !relationships.add_blocked_by.is_empty() {
            let mut to_remove = Vec::with_capacity(relationships.remove_blocked_by.len());
            for blocker in &relationships.remove_blocked_by {
                let (_, id, label) = self.guard_related(asking, target, blocker).await?;
                to_remove.push((id, label));
            }
            let mut to_add = Vec::with_capacity(relationships.add_blocked_by.len());
            for blocker in &relationships.add_blocked_by {
                let (_, id, label) = self.guard_related(asking, target, blocker).await?;
                to_add.push((id, label));
            }
            let existing = self.current_blocker_ids(asking, target).await?;
            for (blocker_id, blocker_label) in to_remove {
                if existing.contains(&blocker_id) {
                    steps.push(RelationshipStep::RemoveBlocker {
                        blocker_id,
                        blocker_label,
                    });
                }
            }
            for (blocker_id, blocker_label) in to_add {
                if !existing.contains(&blocker_id) {
                    steps.push(RelationshipStep::AddBlocker {
                        blocker_id,
                        blocker_label,
                    });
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
                parent_id,
                replace_parent,
                ..
            } => {
                self.graphql_hierarchy(
                    asking,
                    ADD_SUB_ISSUE,
                    json!({
                        "parent": parent_id,
                        "child": child_id,
                        "replace": replace_parent,
                    }),
                )
                .await?;
            }
            RelationshipStep::RemoveParent { parent_id, .. } => {
                self.graphql_hierarchy(
                    asking,
                    REMOVE_SUB_ISSUE,
                    json!({ "parent": parent_id, "child": child_id }),
                )
                .await?;
            }
            RelationshipStep::ReorderBefore {
                parent_id,
                anchor_id,
                ..
            } => {
                self.graphql_hierarchy(
                    asking,
                    REPRIORITIZE_BEFORE,
                    json!({ "parent": parent_id, "child": child_id, "before": anchor_id }),
                )
                .await?;
            }
            RelationshipStep::ReorderAfter {
                parent_id,
                anchor_id,
                ..
            } => {
                self.graphql_hierarchy(
                    asking,
                    REPRIORITIZE_AFTER,
                    json!({ "parent": parent_id, "child": child_id, "after": anchor_id }),
                )
                .await?;
            }
            RelationshipStep::RemoveBlocker { blocker_id, .. } => {
                self.graphql_dependencies(
                    asking,
                    REMOVE_BLOCKED_BY,
                    json!({ "issue": child_id, "blocker": blocker_id }),
                )
                .await?;
            }
            RelationshipStep::AddBlocker { blocker_id, .. } => {
                self.graphql_dependencies(
                    asking,
                    ADD_BLOCKED_BY,
                    json!({ "issue": child_id, "blocker": blocker_id }),
                )
                .await?;
            }
        }
        Ok(())
    }

    /// Executes `steps` fail-fast in order. If a step fails after earlier
    /// changes (`prior_landed` or earlier steps) already succeeded, the
    /// returned error explicitly lists what landed, what failed, and what
    /// remained unapplied.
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
            if result.is_ok() {
                self.forget_issue(asking, target);
                landed.push(step.describe());
                continue;
            }
            let error = result.unwrap_err();
            let remaining: Vec<_> = steps[index + 1..]
                .iter()
                .map(RelationshipStep::describe)
                .collect();
            let message =
                format_partial_failure(&landed, &step.describe(), &error.message, &remaining);
            return Err(IssueError::new(error.kind, message));
        }
        Ok(())
    }

    /// Reads back fresh relationships after a relationship write, capturing
    /// any read-back failure inside `IssueRelationships::error` so a landed
    /// write is never reported as failed.
    pub(super) async fn fresh_relationships(
        &self,
        asking: &Asking,
        target: &Coordinates,
    ) -> IssueRelationships {
        self.read_relationships(asking, target, &BTreeMap::new())
            .await
            .unwrap_or_else(|error| IssueRelationships {
                error: Some(Box::new(error.kind)),
                ..Default::default()
            })
    }
}

fn format_partial_failure(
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
