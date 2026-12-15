//! Native issue relationships are deliberately read outside the detail cache.
//! A claim, close or reorder need not change the parent issue itself.

use std::collections::BTreeMap;

use serde_json::{Value, json};

use super::{Asking, Coordinates, GitHubIssues, parse, parse::brief};
use crate::{
    forge::ForgeHost,
    issues::IssueError,
    protocol::{ChildIssue, IssueErrorKind, IssueRelationships},
};

pub(super) const BRIEF: &str = "number title state stateReason url repository { nameWithOwner }";
const QUERY: &str = r#"query IssueRelationships($owner:String!, $name:String!, $number:Int!,
    $children:String, $readChildren:Boolean! DEPENDENCY_ARGS) {
    repository(owner:$owner,name:$name) {
        issue(number:$number) {
            parent { BRIEF }
            COUNT
            subIssues(first:100,after:$children) @include(if:$readChildren) {
                pageInfo { hasNextPage endCursor }
                nodes {
                    BRIEF
                    labels(first:100) { pageInfo { hasNextPage } nodes { name } }
                    assignees(first:100) { pageInfo { hasNextPage } nodes { login } }
                    COUNT
                }
            }
            DEPENDENCIES
        }
    }
}"#;
const DEPENDENCIES: &str = r#"
            blockedBy(first:100,after:$blocked_by) @include(if:$readBlockedBy) {
                pageInfo { hasNextPage endCursor }
                nodes { BRIEF }
            }
            blocking(first:100,after:$blocking) @include(if:$readBlocking) {
                pageInfo { hasNextPage endCursor }
                nodes { BRIEF }
            }
"#;

fn query(dependencies: bool) -> String {
    let args =
        "$blocked_by:String, $blocking:String, $readBlockedBy:Boolean!, $readBlocking:Boolean!";
    QUERY
        .replace("DEPENDENCY_ARGS", if dependencies { args } else { "" })
        .replace("DEPENDENCIES", if dependencies { DEPENDENCIES } else { "" })
        .replace(
            "COUNT",
            if dependencies {
                "issueDependenciesSummary { blockedBy }"
            } else {
                ""
            },
        )
        .replace("BRIEF", BRIEF)
}

fn open_blocker_count(node: &Value) -> Option<u64> {
    // totalBlockedBy also includes closed issues.
    node["issueDependenciesSummary"]["blockedBy"].as_u64()
}

pub(super) fn overview(node: &Value, host: &ForgeHost) -> IssueRelationships {
    let parent = brief(&node["parent"], host);
    IssueRelationships {
        parent_known: parent.is_some() || node.get("parent").is_some_and(Value::is_null),
        parent,
        open_blocker_count: open_blocker_count(node),
        ..Default::default()
    }
}

fn child(node: &Value, host: &ForgeHost) -> Option<ChildIssue> {
    let names = |connection: &str, field: &str| {
        node[connection]["nodes"]
            .as_array()?
            .iter()
            .map(|item| parse::optional_text(&item[field]))
            .collect::<Option<Vec<_>>>()
    };
    Some(ChildIssue {
        child: brief(node, host)?,
        labels_truncated: node["labels"]["pageInfo"]["hasNextPage"] == true,
        assignees_truncated: node["assignees"]["pageInfo"]["hasNextPage"] == true,
        labels: names("labels", "name")?,
        assignees: names("assignees", "login")?,
        open_blocker_count: open_blocker_count(node),
    })
}

/// Keep visible nodes in order. An absent page or one with only hidden nodes
/// cannot establish an empty collection.
fn append<T>(
    items: &mut Option<Vec<T>>,
    page: &Value,
    parse: impl Fn(&Value) -> Option<T>,
) -> Option<String> {
    let read = || {
        let nodes = page["nodes"].as_array()?;
        if !nodes.is_empty() && nodes.iter().all(Value::is_null) {
            return None;
        }
        let nodes = nodes
            .iter()
            .filter(|node| !node.is_null())
            .map(parse)
            .collect::<Option<Vec<_>>>()?;
        let info = &page["pageInfo"];
        let next = if info["hasNextPage"].as_bool()? {
            Some(parse::optional_text(&info["endCursor"])?)
        } else {
            None
        };
        Some((nodes, next))
    };
    let Some((nodes, next)) = read() else {
        *items = None;
        return None;
    };
    items.get_or_insert_with(Vec::new).extend(nodes);
    next
}

impl GitHubIssues {
    /// Sub-issues predate dependencies. Try just the hierarchy on older
    /// hosts and remember schema refusals across reads and search pages.
    pub(super) async fn relationship_query(
        &self,
        asking: &Asking,
        document: impl Fn(bool) -> String,
        variables: &Value,
    ) -> Result<Value, IssueError> {
        let key = (
            asking.host.as_str().to_owned(),
            asking.credential.fingerprint().to_owned(),
        );
        for (dependencies, rejections) in [
            (true, &self.inner.dependencies),
            (false, &self.inner.hierarchy),
        ] {
            if rejections.rejected(&key, self.inner.clock.now()) {
                continue;
            }
            match self
                .graphql(asking, &document(dependencies), variables.clone())
                .await
            {
                Err(error) if error.kind == IssueErrorKind::UnsupportedFeature => {
                    rejections.reject(key.clone(), self.inner.clock.now());
                }
                answer => return answer,
            }
        }
        Err(IssueError::new(
            IssueErrorKind::UnsupportedFeature,
            "The tracker does not support issue relationships.",
        ))
    }

    pub(super) async fn read_relationships(
        &self,
        asking: &Asking,
        at: &Coordinates,
        cursors: &BTreeMap<String, String>,
    ) -> Result<IssueRelationships, IssueError> {
        self.read_relationships_with_children(asking, at, cursors, true)
            .await
    }

    pub(super) async fn read_relationships_with_children(
        &self,
        asking: &Asking,
        at: &Coordinates,
        cursors: &BTreeMap<String, String>,
        include_children: bool,
    ) -> Result<IssueRelationships, IssueError> {
        let mut result = IssueRelationships::default();
        let mut pending = cursors.clone();
        // Two pages of 100 per collection per tool call. Ask only for
        // unfinished connections on the next page.
        for page in 0..2 {
            let mut variables = at.variables();
            for (key, flag) in [
                ("children", "readChildren"),
                ("blocked_by", "readBlockedBy"),
                ("blocking", "readBlocking"),
            ] {
                let want = (include_children || key != "children")
                    && (pending.is_empty() || pending.contains_key(key));
                variables[flag] = json!(want);
                variables[key] = json!(pending.get(key));
            }
            let data = match self.relationship_query(asking, query, &variables).await {
                Ok(data) => data,
                Err(error) if page == 0 => return Err(error),
                Err(error) => {
                    result.error = Some(Box::new(error.kind));
                    break;
                }
            };
            let node = &data["repository"]["issue"];
            if page == 0 {
                result = overview(node, &asking.host);
            }
            if ["subIssues", "blockedBy", "blocking"].iter().any(|field| {
                node[field]["nodes"]
                    .as_array()
                    .is_some_and(|nodes| nodes.iter().any(Value::is_null))
            }) {
                result.error = Some(Box::new(IssueErrorKind::Forbidden));
            }
            pending.clear();
            if variables["readChildren"] == true
                && let Some(cursor) = append(&mut result.children, &node["subIssues"], |n| {
                    child(n, &asking.host)
                })
            {
                pending.insert("children".into(), cursor);
            }
            for (key, flag, field, items) in [
                (
                    "blocked_by",
                    "readBlockedBy",
                    "blockedBy",
                    &mut result.blocked_by,
                ),
                ("blocking", "readBlocking", "blocking", &mut result.blocking),
            ] {
                if variables[flag] == true
                    && let Some(cursor) = append(items, &node[field], |n| brief(n, &asking.host))
                {
                    pending.insert(key.into(), cursor);
                }
            }
            if pending.is_empty() {
                break;
            }
        }
        result.next_cursors = pending;
        Ok(result)
    }
}
