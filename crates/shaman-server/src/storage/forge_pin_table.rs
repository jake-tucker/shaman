//! What each Session's Agents may change on a Forge (ADR-0112), as the
//! `session_forge_pins` table records it: pinned once, before the Session's
//! first Turn, and never moved. A row is handed the storage writer before the
//! Session's Provider starts, ahead of everything its Agent moves, so nothing
//! of that is ever read back without it.

use std::collections::HashMap;

use diesel::prelude::*;

use super::{StorageError, StorageRepository, connect};
use crate::{protocol::SessionId, sessions::PinnedRemote};

diesel::table! {
    session_forge_pins (session_id) {
        session_id -> Text,
        remotes_json -> Text,
    }
}

/// Every Session's pin, those of Sessions deleted since taken away. One this
/// build cannot read pins its Session to nothing.
pub(super) fn read_pins(
    connection: &mut SqliteConnection,
) -> Result<HashMap<SessionId, Vec<PinnedRemote>>, StorageError> {
    let failed = |error: diesel::result::Error| StorageError::Read(error.to_string());
    diesel::sql_query(
        "DELETE FROM session_forge_pins WHERE session_id NOT IN (SELECT id FROM sessions)",
    )
    .execute(connection)
    .map_err(failed)?;
    let rows = session_forge_pins::table
        .select((
            session_forge_pins::session_id,
            session_forge_pins::remotes_json,
        ))
        .load::<(String, String)>(connection)
        .map_err(failed)?;
    Ok(rows
        .into_iter()
        .filter_map(|(id, remotes)| {
            let id = SessionId::from_uuid(uuid::Uuid::parse_str(&id).ok()?);
            let remotes = serde_json::from_str(&remotes).unwrap_or_else(|error| {
                tracing::warn!(session = %id, "what a Session may change is unreadable: {error}");
                Vec::new()
            });
            Some((id, remotes))
        })
        .collect())
}

impl StorageRepository {
    /// Pins `session_id` to `remotes`, unless it is pinned already.
    pub(super) fn pin_forge_remotes(
        &self,
        session_id: SessionId,
        remotes: &[PinnedRemote],
    ) -> Result<(), StorageError> {
        let failed = |error: String| StorageError::WriteForgePin(error);
        let remotes = serde_json::to_string(remotes).map_err(|error| failed(error.to_string()))?;
        let mut connection = connect(&self.database_path)?;
        diesel::insert_or_ignore_into(session_forge_pins::table)
            .values((
                session_forge_pins::session_id.eq(session_id.to_string()),
                session_forge_pins::remotes_json.eq(remotes),
            ))
            .execute(&mut connection)
            .map_err(|error| failed(error.to_string()))?;
        Ok(())
    }
}
