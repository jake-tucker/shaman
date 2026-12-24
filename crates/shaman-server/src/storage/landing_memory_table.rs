//! What this machine remembers was chosen on the Landing (ADR-0129), as the
//! one JSON record `landing_memory` holds.

use diesel::prelude::*;

use super::{StorageError, StorageRepository, on_blocking_task};
use crate::protocol::LandingMemory;

diesel::table! {
    landing_memory (singleton) {
        singleton -> Integer,
        record -> Text,
    }
}

const SINGLETON: i32 = 1;

impl StorageRepository {
    /// What is remembered of the Landing. A record this build cannot decode
    /// counts as nothing remembered: startup goes on, and the worst it costs
    /// is choosing again.
    pub(crate) async fn landing_memory(&self) -> Result<LandingMemory, StorageError> {
        let path = self.database_path.clone();
        on_blocking_task("read what the Landing remembers", move || {
            let mut connection = super::connect(&path)?;
            let record = landing_memory::table
                .find(SINGLETON)
                .select(landing_memory::record)
                .first::<String>(&mut connection)
                .optional()
                .map_err(|error| StorageError::Read(error.to_string()))?;
            Ok(record
                .map(|record| {
                    serde_json::from_str(&record).unwrap_or_else(|error| {
                        tracing::warn!("what the landing remembers no longer decodes: {error}");
                        LandingMemory::default()
                    })
                })
                .unwrap_or_default())
        })
        .await
    }

    /// Stores `memory` over what was remembered before.
    pub(crate) async fn save_landing_memory(
        &self,
        memory: &LandingMemory,
    ) -> Result<(), StorageError> {
        let path = self.database_path.clone();
        let record = serde_json::to_string(memory)
            .map_err(|error| StorageError::WriteLandingMemory(error.to_string()))?;
        on_blocking_task("save what the Landing remembers", move || {
            let mut connection = super::connect(&path)?;
            diesel::insert_into(landing_memory::table)
                .values((
                    landing_memory::singleton.eq(SINGLETON),
                    landing_memory::record.eq(&record),
                ))
                .on_conflict(landing_memory::singleton)
                .do_update()
                .set(landing_memory::record.eq(&record))
                .execute(&mut connection)
                .map(|_| ())
                .map_err(|error| StorageError::WriteLandingMemory(error.to_string()))
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{LandingChoice, LandingMachine};

    #[tokio::test]
    async fn what_is_remembered_reads_back_and_a_damaged_record_counts_as_nothing() {
        let directory = tempfile::tempdir().unwrap();
        let repository = StorageRepository::open(directory.path()).await.unwrap();
        assert_eq!(
            repository.landing_memory().await.unwrap(),
            LandingMemory::default()
        );

        let mut memory = LandingMemory::default();
        for fingerprint in ["aa", "bb"] {
            memory.remember(LandingChoice::Machine(LandingMachine::Remote {
                fingerprint: fingerprint.into(),
            }));
            repository.save_landing_memory(&memory).await.unwrap();
            assert_eq!(repository.landing_memory().await.unwrap(), memory);
        }

        let mut connection = super::super::connect(&repository.database_path).unwrap();
        diesel::update(landing_memory::table)
            .set(landing_memory::record.eq("{\"machine\":7}"))
            .execute(&mut connection)
            .unwrap();
        assert_eq!(
            repository.landing_memory().await.unwrap(),
            LandingMemory::default()
        );
    }
}
