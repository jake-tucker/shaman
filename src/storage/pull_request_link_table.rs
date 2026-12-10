//! The pull requests each Session links, as the `session_pr_links` table
//! records them: one row a link, keyed by the Session and the pull request,
//! lower-cased, and never by where the Session works, so a link Moves with its
//! Session and a Session's deletion takes its links with it. A Session's links
//! are read with it and written whole, behind its own save, as they change.

use std::collections::HashMap;

use diesel::prelude::*;

use super::{StorageError, StorageRepository, connect, stamp_column};
use crate::protocol::{
    ForgeKind, PullRequestLinkSource, PullRequestRef, PullRequestSnapshot, SessionId,
    SessionPullRequestLink, SessionTimestamp,
};

diesel::table! {
    session_pr_links (session_id, forge, host, repository, number) {
        session_id -> Text,
        forge -> Text,
        host -> Text,
        repository -> Text,
        number -> BigInt,
        url -> Nullable<Text>,
        source -> Text,
        linked_at -> BigInt,
        snapshot -> Nullable<Text>,
    }
}

#[derive(Insertable, Queryable, Selectable)]
#[diesel(table_name = session_pr_links)]
#[diesel(treat_none_as_null = true)]
struct StoredLink {
    session_id: String,
    forge: String,
    host: String,
    repository: String,
    number: i64,
    url: Option<String>,
    source: String,
    linked_at: i64,
    snapshot: Option<String>,
}

/// The word `value` — one of the protocol's kinds — is spelled as.
fn word<T: serde::Serialize>(value: &T) -> String {
    serde_json::to_value(value)
        .ok()
        .and_then(|value| value.as_str().map(str::to_owned))
        .unwrap_or_default()
}

/// `word` read as one of the protocol's kinds: one this build does not know
/// reads as its `Unknown`.
fn read_word<T: serde::de::DeserializeOwned>(word: &str) -> Option<T> {
    serde_json::from_value(serde_json::Value::String(word.to_owned())).ok()
}

impl StoredLink {
    /// `link` as `session_id`'s row, or none for a pull request no row may
    /// name.
    fn of(session_id: SessionId, link: &SessionPullRequestLink) -> Option<Self> {
        let pull_request = link.pull_request.normalized()?;
        Some(Self {
            session_id: session_id.to_string(),
            forge: word(&pull_request.forge),
            host: pull_request.host,
            repository: pull_request.repository,
            number: i64::try_from(pull_request.number).ok()?,
            url: link.url.clone(),
            source: link.source.as_str().to_owned(),
            linked_at: stamp_column(link.linked_at),
            snapshot: link
                .snapshot
                .as_ref()
                .and_then(|snapshot| serde_json::to_string(snapshot).ok()),
        })
    }

    /// The link the row records, and the Session it is of; a snapshot this
    /// build cannot read is left out, to be read again.
    fn readable(self) -> Option<(String, SessionPullRequestLink)> {
        let link = SessionPullRequestLink {
            pull_request: PullRequestRef {
                forge: read_word(&self.forge).unwrap_or(ForgeKind::Unknown),
                host: self.host,
                repository: self.repository,
                number: u64::try_from(self.number).ok()?,
            },
            url: self.url,
            source: read_word(&self.source).unwrap_or(PullRequestLinkSource::Unknown),
            linked_at: SessionTimestamp(u64::try_from(self.linked_at).unwrap_or_default()),
            snapshot: self
                .snapshot
                .and_then(|snapshot| serde_json::from_str::<PullRequestSnapshot>(&snapshot).ok()),
        };
        Some((self.session_id, link))
    }
}

/// Every Session's links — or `session_id`'s alone — by the Session, each
/// Session's in the order they were linked.
pub(super) fn read_links(
    connection: &mut SqliteConnection,
    session_id: Option<&str>,
) -> Result<HashMap<String, Vec<SessionPullRequestLink>>, StorageError> {
    let mut query = session_pr_links::table
        .select(StoredLink::as_select())
        .order((session_pr_links::session_id, session_pr_links::linked_at))
        .into_boxed();
    if let Some(session_id) = session_id {
        query = query.filter(session_pr_links::session_id.eq(session_id.to_owned()));
    }
    let rows = query
        .load::<StoredLink>(connection)
        .map_err(|error| StorageError::Read(error.to_string()))?;
    let mut links: HashMap<String, Vec<SessionPullRequestLink>> = HashMap::new();
    for (session, link) in rows.into_iter().filter_map(StoredLink::readable) {
        links.entry(session).or_default().push(link);
    }
    Ok(links)
}

impl StorageRepository {
    /// Records `links` as every pull request `session_id` links, in place of
    /// what it linked before, all at once.
    pub(super) fn write_pull_request_links(
        &self,
        session_id: SessionId,
        links: &[SessionPullRequestLink],
    ) -> Result<(), StorageError> {
        let failed = |error: diesel::result::Error| StorageError::Write {
            session_id,
            message: error.to_string(),
        };
        let mut connection = connect(&self.database_path)?;
        let rows = links
            .iter()
            .filter_map(|link| StoredLink::of(session_id, link))
            .collect::<Vec<_>>();
        connection
            .immediate_transaction(|connection| {
                diesel::delete(
                    session_pr_links::table
                        .filter(session_pr_links::session_id.eq(session_id.to_string())),
                )
                .execute(connection)?;
                for row in &rows {
                    diesel::insert_into(session_pr_links::table)
                        .values(row)
                        .on_conflict_do_nothing()
                        .execute(connection)?;
                }
                Ok(())
            })
            .map_err(failed)
    }

    /// The pull requests `session_id` links, as storage holds them.
    #[cfg(test)]
    pub(crate) async fn pull_request_links(
        &self,
        session_id: SessionId,
    ) -> Result<Vec<SessionPullRequestLink>, StorageError> {
        let path = self.database_path.clone();
        super::on_blocking_task("reading Pull Request Links", move || {
            let mut connection = connect(&path)?;
            Ok(read_links(&mut connection, Some(&session_id.to_string()))?
                .remove(&session_id.to_string())
                .unwrap_or_default())
        })
        .await
    }
}
