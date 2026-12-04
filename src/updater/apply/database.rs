//! The Session database's copy an apply takes before it replaces anything, and puts back where the new version fails
//! (ADR-0100). Storage runs SQLite in WAL mode and refuses a schema newer than its own, so binaries rolled back past a
//! migration the new version ran need the database from before it.
//!
//! The copy is taken with the old Server stopped and the Channel's election held, so nothing writes the database
//! meanwhile: the WAL is checkpointed into the database and truncated, and the database alone copied. It fails closed:
//! a copy that could not be taken stops the apply before any binary is touched.

use std::path::{Path, PathBuf};

use diesel::{
    Connection, QueryableByName, RunQueryDsl, sql_types::Integer, sqlite::SqliteConnection,
};

use super::{
    disk::{ApplyFs, retrying},
    swap::ApplyFailure,
};
use crate::{runtime::protect_current_user_file, updater::Platform};

/// The Session database, in a Channel's data directory.
pub(crate) const DATABASE_FILE: &str = "shaman.db";

/// The database's write-ahead log and shared memory, which the version that wrote them leaves beside it.
fn companions(database: &Path) -> [PathBuf; 2] {
    let name = database.as_os_str().to_owned();
    ["-wal", "-shm"].map(|suffix| {
        let mut path = name.clone();
        path.push(suffix);
        PathBuf::from(path)
    })
}

#[derive(QueryableByName)]
struct Checkpoint {
    #[diesel(sql_type = Integer)]
    busy: i32,
}

/// Copies the Session database in `data_dir`, where there is one, into `backup_dir` after folding its WAL into it,
/// answering the copy's path: `None` where there was no database to copy.
pub(crate) fn snapshot(
    disk: &dyn ApplyFs,
    data_dir: &Path,
    backup_dir: &Path,
) -> Result<Option<PathBuf>, ApplyFailure> {
    let database = data_dir.join(DATABASE_FILE);
    if !disk.exists(&database) {
        return Ok(None);
    }
    let fail = |doing: &str, error: &dyn std::fmt::Display| {
        ApplyFailure::from(format!("could not {doing} the session database: {error}"))
    };
    checkpoint(&database).map_err(|error| fail("checkpoint", &error))?;
    let _ = disk.remove(backup_dir);
    disk.create_dir_all(backup_dir)
        .map_err(|error| fail("make room to copy", &error))?;
    let copy = backup_dir.join(DATABASE_FILE);
    let copied = disk
        .copy_file(&database, &copy)
        .map_err(|error| fail("copy", &error))
        .and_then(|_| {
            protect_current_user_file(&copy).map_err(|error| fail("protect the copy of", &error))
        });
    if let Err(failure) = copied {
        let _ = disk.remove(backup_dir);
        return Err(failure);
    }
    Ok(Some(copy))
}

/// Folds `database`'s WAL into it and truncates the WAL, failing where any of it is left unfolded.
fn checkpoint(database: &Path) -> Result<(), String> {
    let url = database
        .to_str()
        .ok_or_else(|| format!("{} is no path SQLite can open", database.display()))?;
    let mut connection = SqliteConnection::establish(url).map_err(|error| error.to_string())?;
    let rows: Vec<Checkpoint> = diesel::sql_query("PRAGMA wal_checkpoint(TRUNCATE)")
        .load(&mut connection)
        .map_err(|error| error.to_string())?;
    if rows.iter().any(|row| row.busy != 0) {
        return Err("another connection is still writing it".to_owned());
    }
    Ok(())
}

/// Puts the Session database in `data_dir` back as it was when `backup` was taken, removing the WAL and shared memory
/// the failed version left beside it; where there was no database then, removes the one the failed version made.
pub(crate) fn restore(
    disk: &dyn ApplyFs,
    data_dir: &Path,
    backup: Option<&Path>,
) -> Result<(), ApplyFailure> {
    let database = data_dir.join(DATABASE_FILE);
    let fail = |doing: &str, error: std::io::Error| {
        ApplyFailure::from(format!("could not {doing} the session database: {error}"))
    };
    // A Server just ended may hold these a moment longer on Windows.
    for companion in companions(&database) {
        retrying(disk, Platform::this(), || disk.remove(&companion))
            .map_err(|error| fail("clear what the new version left of", error))?;
    }
    match backup {
        Some(backup) => {
            let restoring = data_dir.join(format!(".{DATABASE_FILE}.restoring"));
            disk.copy_file(backup, &restoring)
                .map_err(|error| fail("copy back", error))?;
            let _ = protect_current_user_file(&restoring);
            retrying(disk, Platform::this(), || {
                disk.rename(&restoring, &database)
            })
            .map_err(|error| {
                let _ = disk.remove(&restoring);
                fail("put back", error)
            })
        }
        None => disk
            .remove(&database)
            .map_err(|error| fail("remove the new version's", error)),
    }
}

#[cfg(test)]
mod tests {
    use diesel::sql_types::Text;

    use super::{
        super::disk::{
            OsFs,
            faults::{Fault, FaultyFs, Op},
        },
        *,
    };

    #[derive(QueryableByName)]
    struct Row {
        #[diesel(sql_type = Text)]
        value: String,
    }

    fn connect(database: &Path) -> SqliteConnection {
        SqliteConnection::establish(database.to_str().unwrap()).unwrap()
    }

    fn values(database: &Path) -> Vec<String> {
        diesel::sql_query("SELECT value FROM kept ORDER BY value")
            .load::<Row>(&mut connect(database))
            .unwrap()
            .into_iter()
            .map(|row| row.value)
            .collect()
    }

    /// A WAL-mode database holding `before`, with a connection left open whose writes are still in the WAL.
    fn database_in_wal(data_dir: &Path) -> SqliteConnection {
        let database = data_dir.join(DATABASE_FILE);
        let mut connection = connect(&database);
        for statement in [
            "PRAGMA journal_mode = WAL",
            "PRAGMA wal_autocheckpoint = 0",
            "CREATE TABLE kept (value TEXT NOT NULL)",
            "INSERT INTO kept (value) VALUES ('before')",
        ] {
            diesel::sql_query(statement)
                .execute(&mut connection)
                .unwrap();
        }
        connection
    }

    #[test]
    fn the_copy_holds_what_was_still_in_the_wal() {
        let data = tempfile::tempdir().unwrap();
        let open = database_in_wal(data.path());
        let backup_dir = data.path().join("updates/backup/0.1.0");
        let copy = snapshot(&OsFs, data.path(), &backup_dir).unwrap().unwrap();
        drop(open);
        assert_eq!(copy, backup_dir.join(DATABASE_FILE));
        // Opened alone, with no WAL beside it, the copy has every row.
        assert_eq!(values(&copy), ["before"]);
        assert!(!companions(&copy)[0].exists());
    }

    #[test]
    fn no_database_is_no_copy_and_restoring_removes_what_the_new_version_made() {
        let data = tempfile::tempdir().unwrap();
        let backup_dir = data.path().join("backup");
        assert_eq!(snapshot(&OsFs, data.path(), &backup_dir).unwrap(), None);
        drop(database_in_wal(data.path()));
        restore(&OsFs, data.path(), None).unwrap();
        assert!(!data.path().join(DATABASE_FILE).exists());
    }

    #[test]
    fn restoring_puts_back_the_copy_and_clears_the_new_versions_wal() {
        let data = tempfile::tempdir().unwrap();
        drop(database_in_wal(data.path()));
        let backup_dir = data.path().join("backup");
        let copy = snapshot(&OsFs, data.path(), &backup_dir).unwrap();
        // The new version writes, and crashes leaving a WAL and shared memory of its own beside the database.
        diesel::sql_query("INSERT INTO kept (value) VALUES ('after')")
            .execute(&mut connect(&data.path().join(DATABASE_FILE)))
            .unwrap();
        for companion in companions(&data.path().join(DATABASE_FILE)) {
            std::fs::write(companion, b"what the new version left").unwrap();
        }
        restore(&OsFs, data.path(), copy.as_deref()).unwrap();
        for companion in companions(&data.path().join(DATABASE_FILE)) {
            assert!(!companion.exists(), "{} is left", companion.display());
        }
        assert_eq!(values(&data.path().join(DATABASE_FILE)), ["before"]);
    }

    #[test]
    fn a_copy_the_disk_cannot_take_fails_closed_and_leaves_no_partial_copy() {
        let data = tempfile::tempdir().unwrap();
        drop(database_in_wal(data.path()));
        let backup_dir = data.path().join("backup");
        let disk = FaultyFs::new().failing(Fault::on(Op::CopyFile, || {
            std::io::Error::from(std::io::ErrorKind::StorageFull)
        }));
        let failure = snapshot(&disk, data.path(), &backup_dir).unwrap_err();
        assert!(
            failure
                .message
                .contains("could not copy the session database"),
            "{failure}"
        );
        assert!(!backup_dir.exists());
        assert_eq!(values(&data.path().join(DATABASE_FILE)), ["before"]);
    }
}
