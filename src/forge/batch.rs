//! Aliased GraphQL batching (ADR-0109): reads of one node each, asked of the
//! same host with the same token within a short window, go out as one query
//! repeating each under an alias of its own, so one request — often one
//! point of the host's limit — answers dozens, and a node the host cannot
//! answer fails alone.

use std::{
    collections::HashMap,
    sync::{Mutex, MutexGuard},
    time::Duration,
};

use serde_json::Value;
use tokio::sync::oneshot;

use super::{
    ApiRequest, Forge, ForgeCredential, ForgeError, ForgeHost, Priority,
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

type Reply = oneshot::Sender<Result<Value, ForgeError>>;

/// One host and token's nodes waiting to go out together under a policy and
/// priority.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct BatchKey {
    host: ForgeHost,
    scope: String,
    policy: BatchPolicy,
    priority: Priority,
}

#[derive(Default)]
struct Gathering {
    /// Which gathering this is, so a window closing flushes only its own.
    generation: u64,
    nodes: Vec<(String, Reply)>,
    credential: Option<ForgeCredential>,
}

/// The batches being gathered.
#[derive(Default)]
pub(crate) struct Batcher {
    gathering: Mutex<HashMap<BatchKey, Gathering>>,
}

impl Batcher {
    fn lock(&self) -> MutexGuard<'_, HashMap<BatchKey, Gathering>> {
        self.gathering
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

impl Forge {
    /// Reads the node `selection` — one top-level GraphQL field, unaliased,
    /// such as `repository(owner: "o", name: "r") { … }` — of `host`, batched
    /// with others asked within `policy`'s window. Answers that field's
    /// value, or why the host could not answer it.
    pub async fn batched(
        &self,
        host: &ForgeHost,
        priority: Priority,
        policy: BatchPolicy,
        selection: &str,
        pinned: Option<&ForgeCredential>,
    ) -> Result<Value, ForgeError> {
        let credential = self.credential(host, pinned).await?;
        let key = BatchKey {
            host: host.clone(),
            scope: credential.fingerprint().to_owned(),
            policy,
            priority,
        };
        let (reply, answer) = oneshot::channel();
        let (full, opened) = {
            let mut gathering = self.inner.batches.lock();
            let batch = gathering.entry(key.clone()).or_default();
            let opened = batch.nodes.is_empty().then_some(batch.generation);
            batch.nodes.push((selection.to_owned(), reply));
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
                    let mut gathering = forge.inner.batches.lock();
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
        let mut query = String::from("query {");
        for (at, (selection, _)) in batch.nodes.iter().enumerate() {
            query.push_str(&format!("\n  n{at}: {selection}"));
        }
        query.push_str("\n}");
        let request =
            ApiRequest::graphql(key.host.clone(), &query, Value::Object(Default::default()))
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
