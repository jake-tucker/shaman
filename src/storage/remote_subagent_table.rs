//! The brokered Subagents this Server's Sessions spawned on Remotes, as the
//! `remote_subagents` table records them (ADR-0095). Each lives as a Session
//! of its own on its Remote, so nothing of it is held here but which Session
//! spawned it, on which Remote, what was last read of it, and what is owed to
//! its Remote while that Remote does not answer. Every row is read at
//! startup, there being few, and each is written on a blocking task of its
//! own as what it records changes.

use diesel::prelude::*;

use super::{StorageError, StorageRepository, connect, on_blocking_task, stamp_column};
use crate::protocol::{SessionId, SessionTimestamp};

diesel::table! {
    remote_subagents (remote_session_id) {
        remote_session_id -> Text,
        parent_session_id -> Text,
        remote_name -> Text,
        pairing_fingerprint -> Text,
        spawn_order -> Integer,
        cached_meta_json -> Text,
        last_seq -> BigInt,
        last_reported_turn_id -> Nullable<Text>,
        pending_delete -> Bool,
        pending_stop -> Bool,
        created_at -> BigInt,
    }
}

/// One remote brokered Subagent as its row records it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct RemoteSubagentRow {
    pub(crate) session_id: SessionId,
    pub(crate) parent_session_id: SessionId,
    /// Its Remote, by the name this Server knows it by.
    pub(crate) remote_name: String,
    /// The key fingerprint of that Remote's Pairing.
    pub(crate) fingerprint: String,
    pub(crate) spawn_order: u32,
    /// What was last read of it, as JSON.
    pub(crate) cached_meta_json: String,
    pub(crate) last_seq: u64,
    pub(crate) pending_delete: bool,
    pub(crate) pending_stop: bool,
    pub(crate) created_at: SessionTimestamp,
}

#[derive(Insertable, AsChangeset, Queryable, Selectable)]
#[diesel(table_name = remote_subagents)]
#[diesel(treat_none_as_null = true)]
struct StoredRemoteSubagent {
    remote_session_id: String,
    parent_session_id: String,
    remote_name: String,
    pairing_fingerprint: String,
    spawn_order: i32,
    cached_meta_json: String,
    last_seq: i64,
    last_reported_turn_id: Option<String>,
    pending_delete: bool,
    pending_stop: bool,
    created_at: i64,
}

impl StoredRemoteSubagent {
    fn of(row: &RemoteSubagentRow) -> Self {
        Self {
            remote_session_id: row.session_id.to_string(),
            parent_session_id: row.parent_session_id.to_string(),
            remote_name: row.remote_name.clone(),
            pairing_fingerprint: row.fingerprint.clone(),
            spawn_order: i32::try_from(row.spawn_order).unwrap_or(i32::MAX),
            cached_meta_json: row.cached_meta_json.clone(),
            last_seq: i64::try_from(row.last_seq).unwrap_or(i64::MAX),
            last_reported_turn_id: None,
            pending_delete: row.pending_delete,
            pending_stop: row.pending_stop,
            created_at: stamp_column(row.created_at),
        }
    }

    /// The row as recorded, or `None` where it names no Session this build
    /// reads, which is passed over.
    fn readable(self) -> Option<RemoteSubagentRow> {
        let read = |id: &str| uuid::Uuid::parse_str(id).ok().map(SessionId::from_uuid);
        Some(RemoteSubagentRow {
            session_id: read(&self.remote_session_id)?,
            parent_session_id: read(&self.parent_session_id)?,
            remote_name: self.remote_name,
            fingerprint: self.pairing_fingerprint,
            spawn_order: u32::try_from(self.spawn_order).unwrap_or_default(),
            cached_meta_json: self.cached_meta_json,
            last_seq: u64::try_from(self.last_seq).unwrap_or_default(),
            pending_delete: self.pending_delete,
            pending_stop: self.pending_stop,
            created_at: SessionTimestamp(u64::try_from(self.created_at).unwrap_or_default()),
        })
    }
}

impl StorageRepository {
    /// Every remote brokered Subagent recorded, in the order each was
    /// spawned.
    pub(crate) async fn remote_subagents(&self) -> Result<Vec<RemoteSubagentRow>, StorageError> {
        let path = self.database_path.clone();
        on_blocking_task("reading remote brokered subagents", move || {
            let mut connection = connect(&path)?;
            let rows = remote_subagents::table
                .order((remote_subagents::created_at, remote_subagents::spawn_order))
                .select(StoredRemoteSubagent::as_select())
                .load::<StoredRemoteSubagent>(&mut connection)
                .map_err(|error| StorageError::Read(error.to_string()))?;
            Ok(rows
                .into_iter()
                .filter_map(StoredRemoteSubagent::readable)
                .collect())
        })
        .await
    }

    /// Records `row`, in place of what was recorded of its Subagent before.
    pub(crate) async fn record_remote_subagent(
        &self,
        row: RemoteSubagentRow,
    ) -> Result<(), StorageError> {
        let path = self.database_path.clone();
        on_blocking_task("recording a remote brokered subagent", move || {
            let stored = StoredRemoteSubagent::of(&row);
            let mut connection = connect(&path)?;
            diesel::insert_into(remote_subagents::table)
                .values(&stored)
                .on_conflict(remote_subagents::remote_session_id)
                .do_update()
                .set(&stored)
                .execute(&mut connection)
                .map(|_| ())
                .map_err(|error| StorageError::WriteRemoteSubagent(error.to_string()))
        })
        .await
    }

    /// Forgets the remote brokered Subagent `session_id`, where it was
    /// recorded.
    pub(crate) async fn forget_remote_subagent(
        &self,
        session_id: SessionId,
    ) -> Result<(), StorageError> {
        let path = self.database_path.clone();
        on_blocking_task("forgetting a remote brokered subagent", move || {
            let mut connection = connect(&path)?;
            diesel::delete(
                remote_subagents::table
                    .filter(remote_subagents::remote_session_id.eq(session_id.to_string())),
            )
            .execute(&mut connection)
            .map(|_| ())
            .map_err(|error| StorageError::WriteRemoteSubagent(error.to_string()))
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(pending_delete: bool) -> RemoteSubagentRow {
        RemoteSubagentRow {
            session_id: SessionId::new(),
            parent_session_id: SessionId::new(),
            remote_name: "studio".to_owned(),
            fingerprint: "SHA256:abc".to_owned(),
            spawn_order: 2,
            cached_meta_json: "{}".to_owned(),
            last_seq: 41,
            pending_delete,
            pending_stop: false,
            created_at: SessionTimestamp(1_000),
        }
    }

    #[tokio::test]
    async fn a_remote_subagent_recorded_again_replaces_what_was_recorded_and_is_forgotten_once_asked()
     {
        let directory = tempfile::tempdir().expect("create a data directory");
        let repository = StorageRepository::open(directory.path())
            .await
            .expect("open storage");
        let first = row(false);
        let other = row(false);
        repository
            .record_remote_subagent(first.clone())
            .await
            .expect("record the first");
        repository
            .record_remote_subagent(other.clone())
            .await
            .expect("record the other");
        let mut owed = first.clone();
        owed.pending_delete = true;
        owed.last_seq = 42;
        repository
            .record_remote_subagent(owed.clone())
            .await
            .expect("record the first again");
        let read = repository.remote_subagents().await.expect("read them");
        assert_eq!(read.len(), 2);
        assert!(read.contains(&owed));
        assert!(read.contains(&other));
        repository
            .forget_remote_subagent(first.session_id)
            .await
            .expect("forget the first");
        assert_eq!(
            repository.remote_subagents().await.expect("read them"),
            vec![other]
        );
    }
}
