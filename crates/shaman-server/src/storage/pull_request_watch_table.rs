//! The Watch each Pull Request Link has (ADR-0111), as the
//! `session_pr_watches` table records it: at most one row a link, keyed as
//! the link is and gone with it. Writing a Session's links replaces them all,
//! which takes their Watches' rows too, so the two are always written
//! together, in the one transaction.

use std::collections::HashMap;

use diesel::prelude::*;

use super::{StorageError, pull_request_link_table::PullRequestKeyColumns, stamp_column};
use crate::{
    forge::pr_watch::PullRequestWatch,
    protocol::{PullRequestRef, SessionTimestamp},
    provider::PullRequestWatchUpdate,
};

/// All server-run watches travel with the same save, including while the
/// session's history is evicted.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct StoredServerWatches {
    pub(crate) pull_requests: Vec<StoredPullRequestWatch>,
    pub(crate) workflows: Vec<crate::sessions::WorkflowWatch>,
}

#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub(crate) struct Delivery<T> {
    pub(crate) owed: Vec<T>,
    /// After a restart there is no provider left to acknowledge a handover.
    #[serde(skip)]
    pub(crate) handed: usize,
    pub(crate) failed_wakes: u32,
}

impl<T> Default for Delivery<T> {
    fn default() -> Self {
        Self {
            owed: vec![],
            handed: 0,
            failed_wakes: 0,
        }
    }
}

/// The Watch of one pull request a Session links: the one following it,
/// where one is, what the last to end remembered, and what either found that
/// the Session's Agent has yet to be told.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct StoredPullRequestWatch {
    /// Normalized, as its link's is.
    pub(crate) pull_request: PullRequestRef,
    pub(crate) active: Option<PullRequestWatch>,
    pub(crate) ended: Option<PullRequestWatch>,
    /// Since when it holds its Session Monitoring, while it does.
    pub(crate) holding_since: Option<SessionTimestamp>,
    pub(crate) delivery: Delivery<PullRequestWatchUpdate>,
    pub(crate) last_checked_at: Option<SessionTimestamp>,
}

impl StoredPullRequestWatch {
    /// One nothing has followed yet.
    pub(crate) fn unwatched(pull_request: PullRequestRef) -> Self {
        Self {
            pull_request,
            active: None,
            ended: None,
            holding_since: None,
            delivery: Delivery::default(),
            last_checked_at: None,
        }
    }
}

diesel::table! {
    session_pr_watches (session_id, forge, host, repository, number) {
        session_id -> Text,
        forge -> Text,
        host -> Text,
        repository -> Text,
        number -> BigInt,
        holding_since -> Nullable<BigInt>,
        watch_json -> Nullable<Text>,
        ended_watch_json -> Nullable<Text>,
        pending_wake_json -> Nullable<Text>,
        pending_wake_attempts -> Integer,
        last_checked_at -> Nullable<BigInt>,
    }
}

#[derive(Insertable, Queryable, Selectable)]
#[diesel(table_name = session_pr_watches)]
#[diesel(treat_none_as_null = true)]
pub(super) struct PullRequestWatchRow {
    session_id: String,
    forge: String,
    host: String,
    repository: String,
    number: i64,
    holding_since: Option<i64>,
    watch_json: Option<String>,
    ended_watch_json: Option<String>,
    pending_wake_json: Option<String>,
    pending_wake_attempts: i32,
    last_checked_at: Option<i64>,
}

fn json<T: serde::Serialize>(value: &T) -> Option<String> {
    serde_json::to_string(value).ok()
}

/// `column` read as what it keeps; none, said in the log, where this build
/// cannot read it.
fn read_json<T: serde::de::DeserializeOwned>(column: Option<&str>, what: &str) -> Option<T> {
    serde_json::from_str(column?)
        .map_err(|error| tracing::warn!("a stored pull request {what} is unreadable: {error}"))
        .ok()
}

fn stamp(column: i64) -> SessionTimestamp {
    SessionTimestamp(u64::try_from(column).unwrap_or_default())
}

impl PullRequestWatchRow {
    /// The rows of `watches`, of the Session `session_id`.
    pub(super) fn of_session(session_id: &str, watches: &[StoredPullRequestWatch]) -> Vec<Self> {
        watches
            .iter()
            .filter_map(|watch| Self::of(session_id, watch))
            .collect()
    }

    fn of(session_id: &str, watch: &StoredPullRequestWatch) -> Option<Self> {
        let key = PullRequestKeyColumns::of(&watch.pull_request)?;
        Some(Self {
            session_id: session_id.to_owned(),
            forge: key.forge,
            host: key.host,
            repository: key.repository,
            number: key.number,
            holding_since: watch.holding_since.map(stamp_column),
            watch_json: watch.active.as_ref().and_then(json),
            ended_watch_json: watch.ended.as_ref().and_then(json),
            pending_wake_json: (!watch.delivery.owed.is_empty())
                .then(|| json(&watch.delivery.owed))
                .flatten(),
            pending_wake_attempts: i32::try_from(watch.delivery.failed_wakes).unwrap_or(i32::MAX),
            last_checked_at: watch.last_checked_at.map(stamp_column),
        })
    }

    /// The Watch the row records, and the Session it is of.
    fn readable(self) -> Option<(String, StoredPullRequestWatch)> {
        let pull_request = PullRequestKeyColumns {
            forge: self.forge,
            host: self.host,
            repository: self.repository,
            number: self.number,
        }
        .read()?;
        Some((
            self.session_id,
            StoredPullRequestWatch {
                pull_request,
                holding_since: self.holding_since.map(stamp),
                active: read_json(self.watch_json.as_deref(), "watch"),
                ended: read_json(self.ended_watch_json.as_deref(), "watch that ended"),
                delivery: Delivery {
                    owed: read_json(self.pending_wake_json.as_deref(), "update")
                        .unwrap_or_default(),
                    handed: 0,
                    failed_wakes: u32::try_from(self.pending_wake_attempts).unwrap_or_default(),
                },
                last_checked_at: self.last_checked_at.map(stamp),
            },
        ))
    }
}

diesel::table! {
    session_workflow_watches (session_id) {
        session_id -> Text,
        watches_json -> Text,
    }
}

/// Every Session's Watches — or `session_id`'s alone — by the Session.
pub(super) fn read_watches(
    connection: &mut SqliteConnection,
    session_id: Option<&str>,
) -> Result<HashMap<String, StoredServerWatches>, StorageError> {
    let mut query = session_pr_watches::table
        .select(PullRequestWatchRow::as_select())
        .into_boxed();
    if let Some(session_id) = session_id {
        query = query.filter(session_pr_watches::session_id.eq(session_id.to_owned()));
    }
    let rows = query
        .load::<PullRequestWatchRow>(connection)
        .map_err(|error| StorageError::Read(error.to_string()))?;
    let mut watches = HashMap::<String, StoredServerWatches>::new();
    for (session, watch) in rows.into_iter().filter_map(PullRequestWatchRow::readable) {
        watches
            .entry(session)
            .or_default()
            .pull_requests
            .push(watch);
    }
    let mut query = session_workflow_watches::table.into_boxed();
    if let Some(id) = session_id {
        query = query.filter(session_workflow_watches::session_id.eq(id.to_owned()));
    }
    let rows = query
        .load::<(String, String)>(connection)
        .map_err(|error| StorageError::Read(error.to_string()))?;
    for (session, json) in rows {
        if let Some(workflows) = read_json(Some(&json), "workflow watches") {
            watches.entry(session).or_default().workflows = workflows;
        }
    }
    Ok(watches)
}

/// Writes `rows`, of a Session whose links were just replaced, within the
/// transaction that replaced them.
pub(super) fn write_watches(
    connection: &mut SqliteConnection,
    id: &str,
    rows: &[PullRequestWatchRow],
    workflows: Option<&str>,
) -> QueryResult<()> {
    if !rows.is_empty() {
        diesel::insert_into(session_pr_watches::table)
            .values(rows)
            .execute(connection)?;
    }
    use self::session_workflow_watches::dsl::*;
    diesel::delete(session_workflow_watches.filter(session_id.eq(id))).execute(connection)?;
    if let Some(encoded) = workflows {
        diesel::insert_into(session_workflow_watches)
            .values((session_id.eq(id), watches_json.eq(encoded)))
            .execute(connection)?;
    }
    Ok(())
}
