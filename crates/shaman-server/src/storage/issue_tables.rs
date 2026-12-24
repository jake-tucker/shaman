//! Issue Links and Saved Views (ADR-0110).
//!
//! A Session's Issue Links are rows of `session_issue_links`, written with
//! the Session itself: a save that writes the Session whole, or one taken
//! after its links changed, replaces every link it holds in the transaction
//! that writes its row, so a Session begun from an issue is never stored
//! without the link it was begun with, and a link never outlives its
//! Session. They are read back with the Session's listing, so every Session
//! carries its links whether or not its history has been read.
//!
//! Saved Views are rows of `issue_saved_views`, each written on its own as
//! the user makes, replaces or removes it, and read whole when asked for.

use std::collections::HashMap;

use diesel::{SqliteConnection, prelude::*};

use super::{StorageError, StorageRepository, on_blocking_task};
use crate::protocol::{
    HiddenWorkspace, IssueFilter, IssueLinkSource, IssueRef, IssueSavedView, IssueSavedViewInput,
    IssueTrackerKind, SessionIssueLink, SessionTimestamp,
};

diesel::table! {
    session_issue_links (session_id, tracker, host, site, scope, issue_key) {
        session_id -> Text,
        tracker -> Text,
        host -> Text,
        site -> Text,
        scope -> Text,
        issue_key -> Text,
        connection_id -> Nullable<Text>,
        display_key -> Text,
        title -> Text,
        url -> Text,
        source -> Text,
        linked_at -> BigInt,
        position -> Integer,
    }
}

diesel::table! {
    issue_saved_views (id) {
        id -> Text,
        name -> Text,
        filter -> Text,
        hide_workspaces -> Text,
        created_at -> BigInt,
        updated_at -> BigInt,
    }
}

/// One Issue Link as `session_issue_links` holds it.
#[derive(Clone, Debug, Insertable, Queryable, Selectable)]
#[diesel(table_name = session_issue_links)]
pub(super) struct IssueLinkRow {
    session_id: String,
    tracker: String,
    host: String,
    site: String,
    scope: String,
    issue_key: String,
    connection_id: Option<String>,
    display_key: String,
    title: String,
    url: String,
    source: String,
    linked_at: i64,
    position: i32,
}

impl IssueLinkRow {
    /// The rows of `links`, held by the Session `session_id`, in order.
    pub(super) fn of_session(session_id: &str, links: &[SessionIssueLink]) -> Vec<Self> {
        links
            .iter()
            .enumerate()
            .map(|(position, link)| {
                let issue = link.issue.normalized();
                Self {
                    session_id: session_id.to_owned(),
                    tracker: issue.tracker.as_str().to_owned(),
                    host: issue.host,
                    site: issue.site,
                    scope: issue.scope,
                    issue_key: issue.key,
                    connection_id: issue.connection_id,
                    display_key: link.display_key.clone(),
                    title: link.title.clone(),
                    url: link.url.clone(),
                    source: link.source.as_str().to_owned(),
                    linked_at: i64::try_from(link.linked_at.0).unwrap_or(i64::MAX),
                    position: i32::try_from(position).unwrap_or(i32::MAX),
                }
            })
            .collect()
    }

    fn into_link(self) -> SessionIssueLink {
        SessionIssueLink {
            issue: IssueRef {
                tracker: IssueTrackerKind::parse(&self.tracker),
                host: self.host,
                site: self.site,
                scope: self.scope,
                key: self.issue_key,
                connection_id: self.connection_id,
            },
            display_key: self.display_key,
            title: self.title,
            url: self.url,
            source: IssueLinkSource::parse(&self.source),
            linked_at: SessionTimestamp(u64::try_from(self.linked_at).unwrap_or(0)),
        }
    }
}

/// Replaces every Issue Link the Session `session_id` holds with `rows`,
/// within the transaction its caller holds open.
pub(super) fn write_links(
    connection: &mut SqliteConnection,
    session_id: &str,
    rows: &[IssueLinkRow],
) -> QueryResult<()> {
    diesel::delete(
        session_issue_links::table.filter(session_issue_links::session_id.eq(session_id)),
    )
    .execute(connection)?;
    if !rows.is_empty() {
        diesel::insert_into(session_issue_links::table)
            .values(rows)
            .execute(connection)?;
    }
    Ok(())
}

/// Every Session's Issue Links, by the Session's stored id, each Session's
/// oldest first.
pub(super) fn every_sessions_links(
    connection: &mut SqliteConnection,
) -> Result<HashMap<String, Vec<SessionIssueLink>>, StorageError> {
    let rows = session_issue_links::table
        .order((
            session_issue_links::session_id.asc(),
            session_issue_links::position.asc(),
        ))
        .select(IssueLinkRow::as_select())
        .load::<IssueLinkRow>(connection)
        .map_err(|error| StorageError::Read(error.to_string()))?;
    let mut by_session: HashMap<String, Vec<SessionIssueLink>> = HashMap::new();
    for row in rows {
        by_session
            .entry(row.session_id.clone())
            .or_default()
            .push(row.into_link());
    }
    Ok(by_session)
}

/// The Issue Links of the Session stored as `session_id`, oldest first.
pub(super) fn links_of(
    connection: &mut SqliteConnection,
    session_id: &str,
) -> Result<Vec<SessionIssueLink>, StorageError> {
    session_issue_links::table
        .filter(session_issue_links::session_id.eq(session_id))
        .order(session_issue_links::position.asc())
        .select(IssueLinkRow::as_select())
        .load::<IssueLinkRow>(connection)
        .map(|rows| rows.into_iter().map(IssueLinkRow::into_link).collect())
        .map_err(|error| StorageError::Read(error.to_string()))
}

#[derive(Queryable, Selectable, Insertable)]
#[diesel(table_name = issue_saved_views)]
struct SavedViewRow {
    id: String,
    name: String,
    filter: String,
    hide_workspaces: String,
    created_at: i64,
    updated_at: i64,
}

impl SavedViewRow {
    fn into_view(self) -> IssueSavedView {
        // A filter or exclusion that no longer decodes is read as none,
        // rather than losing the view.
        let filter = serde_json::from_str::<IssueFilter>(&self.filter).unwrap_or_else(|error| {
            tracing::warn!(view = %self.id, "a Saved View's filter no longer decodes: {error}");
            IssueFilter::default()
        });
        let hide_workspaces = serde_json::from_str::<Vec<HiddenWorkspace>>(&self.hide_workspaces)
            .unwrap_or_else(|error| {
                tracing::warn!(view = %self.id, "a Saved View's exclusions no longer decode: {error}");
                Vec::new()
            });
        IssueSavedView {
            id: self.id,
            name: self.name,
            filter,
            hide_workspaces,
            created_at: SessionTimestamp(u64::try_from(self.created_at).unwrap_or(0)),
            updated_at: SessionTimestamp(u64::try_from(self.updated_at).unwrap_or(0)),
        }
    }
}

fn millis(moment: SessionTimestamp) -> i64 {
    i64::try_from(moment.0).unwrap_or(i64::MAX)
}

fn json(value: &impl serde::Serialize) -> String {
    serde_json::to_string(value).expect("a Saved View's parts always serialize")
}

/// The Saved Views a Server keeps for its user, in its storage.
#[derive(Clone)]
pub(crate) struct SavedViews(StorageRepository);

impl SavedViews {
    pub(crate) fn new(repository: StorageRepository) -> Self {
        Self(repository)
    }

    /// Every Saved View, in the order they were made.
    pub(crate) async fn list(&self) -> Result<Vec<IssueSavedView>, StorageError> {
        let path = self.0.database_path.clone();
        on_blocking_task("read Saved Views", move || {
            let mut connection = super::connect(&path)?;
            issue_saved_views::table
                .order((
                    issue_saved_views::created_at.asc(),
                    issue_saved_views::id.asc(),
                ))
                .select(SavedViewRow::as_select())
                .load::<SavedViewRow>(&mut connection)
                .map(|rows| rows.into_iter().map(SavedViewRow::into_view).collect())
                .map_err(|error| StorageError::Read(error.to_string()))
        })
        .await
    }

    /// Keeps a new Saved View made of `input`, and answers it as kept.
    pub(crate) async fn add(
        &self,
        input: IssueSavedViewInput,
    ) -> Result<IssueSavedView, StorageError> {
        let path = self.0.database_path.clone();
        let now = self.0.clock.now();
        on_blocking_task("save a Saved View", move || {
            let mut connection = super::connect(&path)?;
            let row = SavedViewRow {
                id: uuid::Uuid::new_v4().to_string(),
                name: input.name,
                filter: json(&input.filter),
                hide_workspaces: json(&input.hide_workspaces),
                created_at: millis(now),
                updated_at: millis(now),
            };
            diesel::insert_into(issue_saved_views::table)
                .values(&row)
                .execute(&mut connection)
                .map_err(|error| StorageError::WriteSavedView(error.to_string()))?;
            Ok(row.into_view())
        })
        .await
    }

    /// Replaces the Saved View `id` with one made of `input`, answering it
    /// as kept, or none where no view is kept by that id.
    pub(crate) async fn replace(
        &self,
        id: String,
        input: IssueSavedViewInput,
    ) -> Result<Option<IssueSavedView>, StorageError> {
        let path = self.0.database_path.clone();
        let now = self.0.clock.now();
        on_blocking_task("replace a Saved View", move || {
            let mut connection = super::connect(&path)?;
            let replaced = diesel::update(issue_saved_views::table.find(&id))
                .set((
                    issue_saved_views::name.eq(&input.name),
                    issue_saved_views::filter.eq(json(&input.filter)),
                    issue_saved_views::hide_workspaces.eq(json(&input.hide_workspaces)),
                    issue_saved_views::updated_at.eq(millis(now)),
                ))
                .execute(&mut connection)
                .map_err(|error| StorageError::WriteSavedView(error.to_string()))?;
            if replaced == 0 {
                return Ok(None);
            }
            issue_saved_views::table
                .find(&id)
                .select(SavedViewRow::as_select())
                .first::<SavedViewRow>(&mut connection)
                .optional()
                .map(|row| row.map(SavedViewRow::into_view))
                .map_err(|error| StorageError::Read(error.to_string()))
        })
        .await
    }

    /// Removes the Saved View `id`, answering whether one was kept by it.
    pub(crate) async fn remove(&self, id: String) -> Result<bool, StorageError> {
        let path = self.0.database_path.clone();
        on_blocking_task("remove a Saved View", move || {
            let mut connection = super::connect(&path)?;
            diesel::delete(issue_saved_views::table.find(&id))
                .execute(&mut connection)
                .map(|removed| removed > 0)
                .map_err(|error| StorageError::WriteSavedView(error.to_string()))
        })
        .await
    }
}
