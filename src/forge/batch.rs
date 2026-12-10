//! Aliased GraphQL batching (ADR-0109): reads of one node each, asked of the
//! same host with the same token within a short window, go out as one query
//! repeating each under an alias of its own, so one request — often one
//! point of the host's limit — answers dozens, and a node the host cannot
//! answer fails alone. What a node reads is never spliced into its text: it
//! names its values as GraphQL variables, which the batch renames for each
//! alias and sends beside the query.

use std::{collections::HashMap, sync::Mutex, time::Duration};

use serde_json::{Map, Value};
use tokio::sync::oneshot;

use super::{
    ApiRequest, Forge, ForgeCredential, ForgeError, ForgeHost, Priority, TokenScope,
    held::lock,
    transport::{BATCH_ANSWER_BYTES, graphql_error},
};
use crate::protocol::ForgeErrorKind;

/// How nodes are gathered into a batch: at most `nodes` a request, each
/// waiting at most `window` for others to join it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct BatchPolicy {
    pub nodes: usize,
    pub window: Duration,
}

impl BatchPolicy {
    /// Reads a person waits on: fifty at most, gathered for 50 ms, which
    /// keeps an answer near half a second for the point a hundred cost.
    pub const INTERACTIVE: Self = Self {
        nodes: 50,
        window: Duration::from_millis(50),
    };
    /// Background reads: twenty-five, gathered for 500 ms, which the host
    /// answers well inside its own timeout.
    pub const BACKGROUND: Self = Self {
        nodes: 25,
        window: Duration::from_millis(500),
    };
    /// Summaries and Watch fingerprints read together: twenty-five, gathered
    /// for 10 ms.
    pub const SUMMARY: Self = Self {
        nodes: 25,
        window: Duration::from_millis(10),
    };
}

/// One node of a batch: a top-level GraphQL field, unaliased, such as
/// `repository(owner: $owner, name: $name) { … }`, and the values of the
/// variables it names, each declared with its GraphQL type. Its values reach
/// the host as variables, so no repository or branch name is ever escaped by
/// hand.
#[derive(Clone, Debug, PartialEq)]
pub struct BatchNode {
    selection: String,
    variables: Vec<BatchVariable>,
}

#[derive(Clone, Debug, PartialEq)]
struct BatchVariable {
    name: String,
    graphql_type: String,
    value: Value,
}

impl BatchNode {
    pub fn new(selection: impl Into<String>) -> Self {
        Self {
            selection: selection.into(),
            variables: Vec::new(),
        }
    }

    /// The node, with `$name` — a GraphQL name — of `graphql_type`, such as
    /// `String!`, holding `value`.
    pub fn variable(mut self, name: &str, graphql_type: &str, value: impl Into<Value>) -> Self {
        assert!(
            is_graphql_name(name),
            "{name:?} is not a GraphQL variable name"
        );
        self.variables.push(BatchVariable {
            name: name.to_owned(),
            graphql_type: graphql_type.to_owned(),
            value: value.into(),
        });
        self
    }

    /// The node's selection under `alias`, each of its variables renamed
    /// `$<alias>_<name>`, and those variables' declarations and values.
    fn aliased(&self, alias: &str) -> (String, Vec<(String, &BatchVariable)>) {
        let renamed = |name: &str| format!("{alias}_{name}");
        let characters = self.selection.chars().collect::<Vec<_>>();
        let mut selection = String::with_capacity(self.selection.len());
        let mut at = 0;
        while at < characters.len() {
            let character = characters[at];
            if character == '"' {
                // A string is copied as it stands, escapes and all.
                selection.push(character);
                at += 1;
                while at < characters.len() {
                    selection.push(characters[at]);
                    if characters[at] == '\\' && at + 1 < characters.len() {
                        selection.push(characters[at + 1]);
                        at += 2;
                        continue;
                    }
                    at += 1;
                    if characters[at - 1] == '"' {
                        break;
                    }
                }
                continue;
            }
            if character == '$' {
                let start = at + 1;
                let mut end = start;
                while end < characters.len()
                    && (characters[end].is_ascii_alphanumeric() || characters[end] == '_')
                {
                    end += 1;
                }
                let name = characters[start..end].iter().collect::<String>();
                if self.variables.iter().any(|variable| variable.name == name) {
                    selection.push('$');
                    selection.push_str(&renamed(&name));
                    at = end;
                    continue;
                }
            }
            selection.push(character);
            at += 1;
        }
        let variables = self
            .variables
            .iter()
            .map(|variable| (renamed(&variable.name), variable))
            .collect();
        (selection, variables)
    }
}

/// Whether `name` is a GraphQL name: a letter or underscore, then letters,
/// digits and underscores.
fn is_graphql_name(name: &str) -> bool {
    let mut characters = name.chars();
    characters
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic() || first == '_')
        && characters.all(|rest| rest.is_ascii_alphanumeric() || rest == '_')
}

type Reply = oneshot::Sender<Result<Value, ForgeError>>;

/// One host and token's nodes waiting to go out together under a policy and
/// priority.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct BatchKey {
    host: ForgeHost,
    scope: TokenScope,
    policy: BatchPolicy,
    priority: Priority,
}

#[derive(Default)]
struct Gathering {
    /// Which gathering this is, so a window closing flushes only its own.
    generation: u64,
    nodes: Vec<(BatchNode, Reply)>,
    credential: Option<ForgeCredential>,
}

/// The batches being gathered.
#[derive(Default)]
pub(crate) struct Batcher {
    gathering: Mutex<HashMap<BatchKey, Gathering>>,
}

impl Forge {
    /// Reads `node` of `host`, batched with others asked within `policy`'s
    /// window. Answers its field's value, or why the host could not answer
    /// it.
    pub async fn batched(
        &self,
        host: &ForgeHost,
        priority: Priority,
        policy: BatchPolicy,
        node: BatchNode,
        pinned: Option<&ForgeCredential>,
    ) -> Result<Value, ForgeError> {
        let credential = self.credential(host, pinned).await?;
        let key = BatchKey {
            host: host.clone(),
            scope: credential.scope().clone(),
            policy,
            priority,
        };
        let (reply, answer) = oneshot::channel();
        let (full, opened) = {
            let mut gathering = lock(&self.inner.batches.gathering);
            let batch = gathering.entry(key.clone()).or_default();
            let opened = batch.nodes.is_empty().then_some(batch.generation);
            batch.nodes.push((node, reply));
            batch.credential.get_or_insert(credential);
            (
                (batch.nodes.len() >= policy.nodes).then(|| take(batch)),
                opened,
            )
        };
        if let Some(full) = full {
            let forge = self.clone();
            let key = key.clone();
            tokio::spawn(async move { forge.send_batch(&key, full).await });
        } else if let Some(generation) = opened {
            let forge = self.clone();
            tokio::spawn(async move {
                tokio::time::sleep(policy.window).await;
                let due = {
                    let mut gathering = lock(&forge.inner.batches.gathering);
                    gathering
                        .get_mut(&key)
                        .filter(|batch| batch.generation == generation && !batch.nodes.is_empty())
                        .map(take)
                };
                if let Some(due) = due {
                    forge.send_batch(&key, due).await;
                }
            });
        }
        answer.await.unwrap_or_else(|_| {
            Err(ForgeError::new(
                ForgeErrorKind::UpstreamUnavailable,
                "the batch it was asked in was dropped",
            ))
        })
    }

    /// Sends `batch` as one aliased query, and answers each node from it.
    async fn send_batch(&self, key: &BatchKey, batch: Gathering) {
        let Some(credential) = batch.credential else {
            return;
        };
        let mut declarations = Vec::new();
        let mut values = Map::new();
        let mut fields = String::new();
        for (at, (node, _)) in batch.nodes.iter().enumerate() {
            let alias = format!("n{at}");
            let (selection, variables) = node.aliased(&alias);
            for (name, variable) in variables {
                declarations.push(format!("${name}: {}", variable.graphql_type));
                values.insert(name, variable.value.clone());
            }
            fields.push_str(&format!("\n  {alias}: {selection}"));
        }
        let query = if declarations.is_empty() {
            format!("query {{{fields}\n}}")
        } else {
            format!("query({}) {{{fields}\n}}", declarations.join(", "))
        };
        let request = ApiRequest::graphql(key.host.clone(), &query, Value::Object(values))
            .priority(key.priority)
            .pinned(credential)
            .max_bytes(BATCH_ANSWER_BYTES);
        let answered = match self.call(request).await {
            Ok(answer) => answer.json::<Value>(),
            Err(error) => Err(error),
        };
        match answered {
            Err(error) => {
                for (_, reply) in batch.nodes {
                    let _ = reply.send(Err(error.clone()));
                }
            }
            Ok(value) => {
                let errors = value
                    .get("errors")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                let data = value.get("data").cloned().unwrap_or(Value::Null);
                for (at, (_, reply)) in batch.nodes.into_iter().enumerate() {
                    let alias = format!("n{at}");
                    let own_errors = errors
                        .iter()
                        .filter(|error| {
                            error
                                .get("path")
                                .and_then(Value::as_array)
                                .and_then(|path| path.first())
                                .and_then(Value::as_str)
                                == Some(alias.as_str())
                        })
                        .cloned()
                        .collect::<Vec<_>>();
                    let node = data.get(&alias).cloned().unwrap_or(Value::Null);
                    let answer = if node.is_null() && !own_errors.is_empty() {
                        Err(graphql_error(&own_errors))
                    } else if data.is_null() && !errors.is_empty() {
                        Err(graphql_error(&errors))
                    } else {
                        Ok(node)
                    };
                    let _ = reply.send(answer);
                }
            }
        }
    }
}

/// The nodes `batch` gathered, leaving it to gather the next.
fn take(batch: &mut Gathering) -> Gathering {
    let taken = Gathering {
        generation: batch.generation,
        nodes: std::mem::take(&mut batch.nodes),
        credential: batch.credential.take(),
    };
    batch.generation += 1;
    taken
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_node_s_variables_are_renamed_for_its_alias_and_nothing_else_is() {
        let node = BatchNode::new(
            "repository(owner: $owner, name: $name) { ref(qualifiedName: $ownerless) \
             { name } label(name: \"$owner \\\" $name\") { id } }",
        )
        .variable("owner", "String!", "o")
        .variable("name", "String!", "r\"; drop");
        let (selection, variables) = node.aliased("n3");
        assert_eq!(
            selection,
            "repository(owner: $n3_owner, name: $n3_name) { ref(qualifiedName: $ownerless) \
             { name } label(name: \"$owner \\\" $name\") { id } }"
        );
        let named = variables
            .iter()
            .map(|(name, variable)| (name.as_str(), variable.value.clone()))
            .collect::<Vec<_>>();
        assert_eq!(
            named,
            [
                ("n3_owner", Value::from("o")),
                ("n3_name", Value::from("r\"; drop"))
            ]
        );
    }

    #[test]
    #[should_panic(expected = "is not a GraphQL variable name")]
    fn a_variable_must_be_a_graphql_name() {
        let _ = BatchNode::new("viewer { login }").variable("a-b", "String!", "x");
    }
}
