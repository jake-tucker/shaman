//! Native issue relationships are deliberately read outside the detail cache.
//! A claim, close or reorder need not change the parent issue itself.

use std::collections::BTreeMap;

use serde_json::{Value, json};

use super::{Asking, Coordinates, GitHubIssues, parse, parse::related};
use crate::{
    forge::ForgeHost,
    protocol::{ChildIssue, IssueRelationships},
};

pub(super) const RELATED: &str = "number title state stateReason url repository { nameWithOwner }";
const QUERY: &str = r#"query IssueRelationships($owner:String!, $name:String!, $number:Int!,
    $children:String, $blocked_by:String, $blocking:String,
    $readChildren:Boolean!, $readBlockedBy:Boolean!, $readBlocking:Boolean!) {
    repository(owner:$owner,name:$name) {
        issue(number:$number) {
            parent { RELATED }
            issueDependenciesSummary { blockedBy }
            subIssues(first:100,after:$children) @include(if:$readChildren) {
                pageInfo { hasNextPage endCursor }
                nodes {
                    RELATED
                    labels(first:100) { nodes { name } }
                    assignees(first:100) { nodes { login } }
                    issueDependenciesSummary { blockedBy }
                }
            }
            blockedBy(first:100,after:$blocked_by) @include(if:$readBlockedBy) {
                pageInfo { hasNextPage endCursor }
                nodes { RELATED }
            }
            blocking(first:100,after:$blocking) @include(if:$readBlocking) {
                pageInfo { hasNextPage endCursor }
                nodes { RELATED }
            }
        }
    }
}"#;

fn count(node: &Value) -> Option<u64> {
    // totalBlockedBy also includes closed issues.
    node["issueDependenciesSummary"]["blockedBy"].as_u64()
}

pub(super) fn overview(node: &Value, host: &ForgeHost) -> IssueRelationships {
    let parent = related(&node["parent"], host);
    IssueRelationships {
        parent_known: parent.is_some() || node.get("parent").is_some_and(Value::is_null),
        parent,
        open_blocker_count: count(node),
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
        child: related(node, host)?,
        labels: names("labels", "name")?,
        assignees: names("assignees", "login")?,
        open_blocker_count: count(node),
    })
}

/// Never present a missing page or an unreadable node as an empty collection.
fn append<T>(
    items: &mut Option<Vec<T>>,
    page: &Value,
    parse: impl Fn(&Value) -> Option<T>,
) -> Option<String> {
    let read = || {
        let nodes = page["nodes"]
            .as_array()?
            .iter()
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
    pub(super) async fn read_relationships(
        &self,
        asking: &Asking,
        at: &Coordinates,
        cursors: &BTreeMap<String, String>,
    ) -> Option<IssueRelationships> {
        let query = QUERY.replace("RELATED", RELATED);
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
                variables[flag] = json!(pending.is_empty() || pending.contains_key(key));
                variables[key] = json!(pending.get(key));
            }
            let data = match self.graphql(asking, &query, variables.clone()).await {
                Ok(data) => data,
                Err(_) if page == 0 => return None,
                Err(_) => break,
            };
            let node = &data["repository"]["issue"];
            if page == 0 {
                result = overview(node, &asking.host);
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
                    && let Some(cursor) = append(items, &node[field], |n| related(n, &asking.host))
                {
                    pending.insert(key.into(), cursor);
                }
            }
            if pending.is_empty() {
                break;
            }
        }
        result.next_cursors = pending;
        Some(result)
    }
}
