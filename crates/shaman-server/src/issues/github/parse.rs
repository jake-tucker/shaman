//! What GitHub's answers say, in the protocol's terms.

use serde_json::Value;
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

use crate::{
    forge::ForgeHost,
    protocol::{
        IssueBrief, IssueComment, IssueDetail, IssueLabel, IssueReactionGroup, IssueReactionKind,
        IssueRef, IssueState, IssueStateCategory, IssueStateOption, IssueSummary, IssueTrackerKind,
        IssueUser, IssueViewerPermissions, SessionTimestamp,
    },
};

/// The state names GitHub's own issues move between, in workflow order.
pub(super) const OPEN: &str = "Open";
pub(super) const COMPLETED: &str = "Completed";
pub(super) const NOT_PLANNED: &str = "Not planned";
pub(super) const DUPLICATE: &str = "Duplicate";

/// The fields of an issue a listing shows, in a GraphQL selection.
pub(super) const SUMMARY_FIELDS: &str = "id number title state stateReason url createdAt updatedAt \
     author { login avatarUrl ... on User { id name } } \
     labels(first: 20) { nodes { name color description } } \
     assignees(first: 10) { nodes { id login name avatarUrl } } \
     comments { totalCount } repository { nameWithOwner }";

/// The fields of a reaction group, in a GraphQL selection.
pub(super) const REACTION_FIELDS: &str =
    "reactionGroups { content viewerHasReacted reactors { totalCount } }";

/// The fields of a comment, in a GraphQL selection.
pub(super) const COMMENT_FIELDS: &str = "id body createdAt updatedAt url \
     author { login avatarUrl ... on User { id name } } \
     reactionGroups { content viewerHasReacted reactors { totalCount } }";

/// The nodes of a connection.
pub(super) fn nodes(connection: &Value) -> Vec<Value> {
    connection["nodes"]
        .as_array()
        .map(|nodes| {
            nodes
                .iter()
                .filter(|node| !node.is_null())
                .cloned()
                .collect()
        })
        .unwrap_or_default()
}

pub(super) fn text(value: &Value) -> String {
    value.as_str().unwrap_or_default().to_owned()
}

pub(super) fn optional_text(value: &Value) -> Option<String> {
    value
        .as_str()
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
}

/// The moment an RFC 3339 timestamp names: the epoch where it names none.
pub(super) fn timestamp(value: &Value) -> SessionTimestamp {
    value
        .as_str()
        .and_then(|text| OffsetDateTime::parse(text, &Rfc3339).ok())
        .map(|moment| {
            SessionTimestamp(
                u64::try_from(moment.unix_timestamp_nanos() / 1_000_000).unwrap_or_default(),
            )
        })
        .unwrap_or(SessionTimestamp(0))
}

/// Someone GitHub names, by GraphQL's fields or REST's.
pub(super) fn user(value: &Value) -> Option<IssueUser> {
    let login = value["login"].as_str()?.to_owned();
    let id = optional_text(&value["id"])
        .or_else(|| optional_text(&value["node_id"]))
        .unwrap_or_else(|| login.clone());
    Some(IssueUser {
        id,
        name: optional_text(&value["name"]),
        avatar_url: optional_text(&value["avatarUrl"])
            .or_else(|| optional_text(&value["avatar_url"])),
        login,
    })
}

pub(super) fn label(value: &Value) -> Option<IssueLabel> {
    Some(IssueLabel {
        name: value["name"].as_str()?.to_owned(),
        color: optional_text(&value["color"]),
        description: optional_text(&value["description"]),
    })
}

/// How an issue in GitHub's `state` closed for `reason` stands.
pub(super) fn state(state: &str, reason: Option<&str>) -> IssueState {
    if state.eq_ignore_ascii_case("open") {
        return IssueState {
            category: IssueStateCategory::Open,
            name: OPEN.to_owned(),
            close_reason: None,
        };
    }
    let reason = reason.map(str::to_ascii_lowercase);
    let (name, reason) = match reason.as_deref() {
        Some("not_planned") => (NOT_PLANNED, "not_planned"),
        Some("duplicate") => (DUPLICATE, "duplicate"),
        _ => (COMPLETED, "completed"),
    };
    IssueState {
        category: IssueStateCategory::Closed,
        name: name.to_owned(),
        close_reason: Some(reason.to_owned()),
    }
}

/// The states GitHub's own issues may move between, `current` flagged.
pub(super) fn standard_states(current: &IssueState) -> Vec<IssueStateOption> {
    [
        (OPEN, IssueStateCategory::Open, None),
        (COMPLETED, IssueStateCategory::Closed, Some("completed")),
        (NOT_PLANNED, IssueStateCategory::Closed, Some("not_planned")),
        (DUPLICATE, IssueStateCategory::Closed, Some("duplicate")),
    ]
    .into_iter()
    .map(|(name, category, close_reason)| IssueStateOption {
        current: current.name == name,
        name: name.to_owned(),
        category,
        close_reason: close_reason.map(str::to_owned),
    })
    .collect()
}

/// The identity and state shared by listings and direct relationships.
pub(super) fn brief(node: &Value, host: &ForgeHost) -> Option<IssueBrief> {
    let number = node["number"].as_u64()?;
    let scope = node["repository"]["nameWithOwner"]
        .as_str()?
        .to_ascii_lowercase();
    Some(IssueBrief {
        issue: IssueRef {
            tracker: IssueTrackerKind::GitHub,
            host: host.as_str().to_owned(),
            site: String::new(),
            scope,
            key: number.to_string(),
            connection_id: None,
        },
        display_key: format!("#{number}"),
        title: text(&node["title"]),
        state: super::planning::status_state(&node["status"]).unwrap_or_else(|| {
            state(
                node["state"].as_str().unwrap_or("OPEN"),
                node["stateReason"].as_str(),
            )
        }),
        url: text(&node["url"]),
    })
}

/// An issue on `host`, as a listing shows it.
pub(super) fn summary(node: &Value, host: &ForgeHost) -> Option<IssueSummary> {
    let related = brief(node, host)?;
    Some(IssueSummary {
        relationships: None,
        issue: related.issue,
        display_key: related.display_key,
        title: related.title,
        state: related.state,
        url: related.url,
        author: user(&node["author"]),
        labels: nodes(&node["labels"]).iter().filter_map(label).collect(),
        assignees: nodes(&node["assignees"]).iter().filter_map(user).collect(),
        comment_count: node["comments"]["totalCount"].as_u64().unwrap_or_default(),
        created_at: timestamp(&node["createdAt"]),
        updated_at: timestamp(&node["updatedAt"]),
        writable: false,
    })
}

/// A reaction by GitHub's GraphQL name, `THUMBS_UP`, or REST's, `+1`.
pub(super) fn reaction_kind(content: &str) -> IssueReactionKind {
    match content {
        "THUMBS_UP" | "+1" => IssueReactionKind::ThumbsUp,
        "THUMBS_DOWN" | "-1" => IssueReactionKind::ThumbsDown,
        "LAUGH" | "laugh" => IssueReactionKind::Laugh,
        "HOORAY" | "hooray" => IssueReactionKind::Hooray,
        "CONFUSED" | "confused" => IssueReactionKind::Confused,
        "HEART" | "heart" => IssueReactionKind::Heart,
        "ROCKET" | "rocket" => IssueReactionKind::Rocket,
        "EYES" | "eyes" => IssueReactionKind::Eyes,
        _ => IssueReactionKind::Unknown,
    }
}

/// GitHub's GraphQL name for `kind`, where it has one.
pub(super) fn reaction_content(kind: IssueReactionKind) -> Option<&'static str> {
    Some(match kind {
        IssueReactionKind::ThumbsUp => "THUMBS_UP",
        IssueReactionKind::ThumbsDown => "THUMBS_DOWN",
        IssueReactionKind::Laugh => "LAUGH",
        IssueReactionKind::Hooray => "HOORAY",
        IssueReactionKind::Confused => "CONFUSED",
        IssueReactionKind::Heart => "HEART",
        IssueReactionKind::Rocket => "ROCKET",
        IssueReactionKind::Eyes => "EYES",
        IssueReactionKind::Unknown => return None,
    })
}

/// The reactions `groups` holds, those nobody gave left out.
pub(super) fn reaction_groups(groups: &Value) -> Vec<IssueReactionGroup> {
    groups
        .as_array()
        .map(|groups| {
            groups
                .iter()
                .filter_map(|group| {
                    let count = group["reactors"]["totalCount"].as_u64().unwrap_or_default();
                    let viewer_reacted = group["viewerHasReacted"].as_bool().unwrap_or(false);
                    (count > 0 || viewer_reacted).then(|| IssueReactionGroup {
                        kind: reaction_kind(group["content"].as_str().unwrap_or_default()),
                        count,
                        viewer_reacted,
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

/// A comment, as GraphQL answers it.
pub(super) fn comment(node: &Value) -> Option<IssueComment> {
    Some(IssueComment {
        id: node["id"].as_str()?.to_owned(),
        author: user(&node["author"]),
        body: text(&node["body"]),
        created_at: timestamp(&node["createdAt"]),
        updated_at: node["updatedAt"]
            .as_str()
            .map(|_| timestamp(&node["updatedAt"])),
        url: optional_text(&node["url"]),
        internal: false,
        reactions: reaction_groups(&node["reactionGroups"]),
    })
}

/// An issue as REST answers one it wrote: what its reader is shown where it
/// cannot be read again at once. What REST does not say — its comments, its
/// timeline, what names it, what this viewer may do beyond what they just
/// did — is left out rather than guessed.
pub(super) fn rest_detail(value: &Value, issue: IssueRef) -> IssueDetail {
    let people = |field: &str| {
        value[field]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(user)
            .collect()
    };
    let state = state(
        value["state"].as_str().unwrap_or("open"),
        value["state_reason"].as_str(),
    );
    IssueDetail {
        states: standard_states(&state),
        summary: IssueSummary {
            relationships: None,
            display_key: format!("#{}", issue.key),
            issue,
            title: text(&value["title"]),
            state,
            url: text(&value["html_url"]),
            author: user(&value["user"]),
            labels: value["labels"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(label)
                .collect(),
            assignees: people("assignees"),
            comment_count: value["comments"].as_u64().unwrap_or_default(),
            created_at: timestamp(&value["created_at"]),
            updated_at: timestamp(&value["updated_at"]),
            writable: false,
        },
        body: text(&value["body"]),
        capabilities: super::capabilities(),
        viewer_permissions: IssueViewerPermissions {
            can_edit: true,
            can_comment: true,
            can_react: true,
            ..IssueViewerPermissions::default()
        },
        comment_audiences: Vec::new(),
        linked_pull_requests: Vec::new(),
        reactions: Vec::new(),
        comments: Vec::new(),
        comments_cursor: None,
        closed_at: optional_text(&value["closed_at"]).map(|_| timestamp(&value["closed_at"])),
        timeline: Vec::new(),
        relationship_errors: Vec::new(),
    }
}

/// A comment, as REST answers one it made: named by its GraphQL node id, as
/// every comment is, so a reaction reaches it.
pub(super) fn rest_comment(value: &Value) -> Option<IssueComment> {
    Some(IssueComment {
        id: value["node_id"].as_str()?.to_owned(),
        author: user(&value["user"]),
        body: text(&value["body"]),
        created_at: timestamp(&value["created_at"]),
        updated_at: value["updated_at"]
            .as_str()
            .map(|_| timestamp(&value["updated_at"])),
        url: optional_text(&value["html_url"]),
        internal: false,
        reactions: Vec::new(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_closed_issue_is_named_for_why_it_closed() {
        assert_eq!(state("OPEN", Some("REOPENED")).name, OPEN);
        assert_eq!(state("CLOSED", Some("NOT_PLANNED")).name, NOT_PLANNED);
        assert_eq!(
            state("closed", Some("duplicate")).close_reason.as_deref(),
            Some("duplicate")
        );
        assert_eq!(state("CLOSED", None).name, COMPLETED);
        let states = standard_states(&state("CLOSED", Some("NOT_PLANNED")));
        assert_eq!(
            states
                .iter()
                .map(|state| state.name.as_str())
                .collect::<Vec<_>>(),
            [OPEN, COMPLETED, NOT_PLANNED, DUPLICATE]
        );
        assert!(states[2].current && !states[1].current);
    }

    #[test]
    fn timestamps_read_as_milliseconds() {
        assert_eq!(
            timestamp(&Value::from("1970-01-01T00:00:01Z")),
            SessionTimestamp(1000)
        );
        assert_eq!(timestamp(&Value::Null), SessionTimestamp(0));
    }
}
