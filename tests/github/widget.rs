//! A pull request whose status can change while a server watches it.
use std::sync::{Arc, Mutex};

use reqwest::Method;
use serde_json::{Value, json};

use crate::support::fake_github::{FakeGithub, FakeResponse, Flavor};

const HEAD: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

/// What a pull request stands at on the fake GitHub, moved by a test.
#[derive(Clone)]
pub struct Standing {
    pub state: &'static str,
    pub head: String,
    branch: &'static str,
    /// Each check's name, status and conclusion.
    pub checks: Vec<(&'static str, &'static str, Option<&'static str>)>,
    /// Each comment's author, what it says, and when, in RFC 3339.
    pub comments: Vec<(&'static str, &'static str, String)>,
    pub mergeable: &'static str,
    /// When a review's thread, longer than one page, was last replied to: the
    /// reply is on its last page.
    pub long_thread: Option<String>,
}

impl Default for Standing {
    fn default() -> Self {
        Self {
            state: "OPEN",
            head: HEAD.to_owned(),
            branch: "fix",
            checks: vec![("test", "IN_PROGRESS", None)],
            comments: Vec::new(),
            mergeable: "MERGEABLE",
            long_thread: None,
        }
    }
}

impl Standing {
    /// Everything any read of it asks for.
    fn answer(&self, number: u64) -> Value {
        let mut counts = std::collections::BTreeMap::<&str, u64>::new();
        for (_, status, conclusion) in &self.checks {
            *counts.entry(conclusion.unwrap_or(status)).or_default() += 1;
        }
        let rollup = if self.checks.is_empty() {
            Value::Null
        } else {
            let state = if self.checks.iter().any(|check| check.2 == Some("FAILURE")) {
                "FAILURE"
            } else if self.checks.iter().any(|check| check.2.is_none()) {
                "PENDING"
            } else {
                "SUCCESS"
            };
            json!({ "state": state, "contexts": {
                "checkRunCountsByState": counts.iter()
                    .map(|(state, count)| json!({ "state": state, "count": count }))
                    .collect::<Vec<_>>(),
                "statusContextCountsByState": [],
                "pageInfo": { "hasNextPage": false, "endCursor": null },
                "nodes": self.checks.iter().map(|(name, status, conclusion)| json!({
                    "__typename": "CheckRun", "name": name, "status": status,
                    "conclusion": conclusion, "isRequired": false,
                    "detailsUrl": format!("https://ci.example/{name}"),
                })).collect::<Vec<_>>(),
            } })
        };
        let commits = json!({ "nodes": [{ "commit": { "statusCheckRollup": rollup } }] });
        json!({ "pullRequest": {
            "number": number, "title": "Fix it", "body": "", "state": self.state,
            "url": format!("https://github.com/acme/widget/pull/{number}"),
            "isDraft": false, "headRefName": self.branch, "baseRefName": "main",
            "headRefOid": self.head, "updatedAt": "2026-12-01T00:00:00Z",
            "mergeable": self.mergeable, "mergeStateStatus": "BLOCKED", "reviewDecision": null,
            "author": { "login": "me" }, "headRepository": { "nameWithOwner": "acme/widget" },
            "headRepositoryOwner": { "login": "acme" },
            "mergeCommit": (self.state == "MERGED")
                .then(|| json!({ "oid": "3b2f958603a51d8c42c4ede02eee7b8cb310b2d9" })),
            "mergeQueueRemovals": { "filteredCount": 0, "nodes": [] },
            "commits": commits, "head": commits,
            "comments": {
                "totalCount": self.comments.len(),
                "pageInfo": { "hasNextPage": false, "endCursor": null },
                "nodes": self.comments.iter().enumerate().map(|(at, (login, body, when))| json!({
                    "id": format!("comment-{at}"), "body": body, "createdAt": when,
                    "updatedAt": when, "lastEditedAt": null, "isMinimized": false,
                    "url": format!("https://github.com/acme/widget/pull/{number}#{at}"),
                    "author": { "login": login },
                })).collect::<Vec<_>>(),
            },
            "reviews": { "totalCount": 0, "nodes": [],
                         "pageInfo": { "hasNextPage": false, "endCursor": null } },
            "reviewThreads": { "totalCount": usize::from(self.long_thread.is_some()),
                               "nodes": self.long_thread.iter().map(|_| json!({
                                   "id": "thread-1", "path": "src/lib.rs", "comments": {
                                       "pageInfo": { "hasNextPage": true, "endCursor": "51" },
                                       "nodes": [],
                                   }
                               })).collect::<Vec<_>>(),
                               "pageInfo": { "hasNextPage": false, "endCursor": null } },
        } })
    }
}

/// A fake GitHub on which every pull request of `acme/widget` stands as a
/// test says.
pub struct Widget {
    pub fake: FakeGithub,
    standing: Arc<Mutex<Standing>>,
}

impl Widget {
    pub async fn start() -> Self {
        let fake = FakeGithub::start(Flavor::DotCom).await;
        let standing = Arc::new(Mutex::new(Standing::default()));
        let answering = Arc::clone(&standing);
        fake.on_graphql_field("repository", move |field, variables| {
            // One asked for by its branch is looked for, and none is found.
            let Some(number) = variables[format!("{}_number", field.key())].as_u64() else {
                return json!({ "pullRequests": { "nodes": [] } });
            };
            answering.lock().unwrap().answer(number)
        });
        let answering = Arc::clone(&standing);
        fake.on_graphql_field("node", move |field, variables| {
            let alias = field.key();
            assert_eq!(variables[format!("{alias}_thread")], "thread-1");
            assert_eq!(variables[format!("{alias}_after")], "51");
            let when = answering.lock().unwrap().long_thread.clone();
            json!({ "comments": {
                "pageInfo": { "hasNextPage": false, "endCursor": null },
                "nodes": [{
                    "id": "reply", "body": "Still wrong here.", "createdAt": when,
                    "updatedAt": when, "lastEditedAt": null, "isMinimized": false,
                    "url": "https://github.com/acme/widget/pull/7#reply",
                    "author": { "login": "octo" },
                }],
            } })
        });
        fake.on(
            Method::GET,
            "/user",
            FakeResponse::json(json!({ "login": "me" })),
        );
        fake.on(
            Method::GET,
            "/repos/acme/widget/actions/runs",
            FakeResponse::json(json!({ "workflow_runs": [] })).with_etag("\"runs\""),
        );
        Self { fake, standing }
    }

    pub fn stands(&self, change: impl FnOnce(&mut Standing)) {
        change(&mut self.standing.lock().unwrap());
    }

    pub fn checks(&self, conclusion: Option<&'static str>) {
        let status = if conclusion.is_some() {
            "COMPLETED"
        } else {
            "IN_PROGRESS"
        };
        self.stands(|standing| standing.checks = vec![("test", status, conclusion)]);
    }

    /// The GraphQL requests asking for fingerprints, and those for anything
    /// more of a watched pull request.
    pub fn reads(&self) -> (usize, usize) {
        let requests = self.fake.graphql_requests();
        let fingerprints = requests
            .iter()
            .filter(|request| request.query.contains("checkRunCountsByState"))
            .count();
        let whole = requests
            .iter()
            .filter(|request| request.query.contains("mergeCommit"))
            .count();
        (fingerprints, whole)
    }
}

pub fn pull_request(number: u64) -> Value {
    json!({ "forge": "github", "host": "github.com", "repository": "acme/widget",
            "number": number })
}
