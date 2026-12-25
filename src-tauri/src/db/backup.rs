//! Verified copy of the database, taken before a schema upgrade.

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{anyhow, Context, Result};
use rusqlite::Connection;

/// The copy still holds data the user may delete later, so it does not stay.
const KEEP_FOR: Duration = Duration::from_secs(7 * 24 * 60 * 60);

pub fn path_for(database: &Path) -> PathBuf {
    database.with_extension("db.pre-upgrade")
}

fn version(conn: &Connection) -> i64 {
    conn.query_row("SELECT MAX(version) FROM schema_version", [], |row| {
        row.get::<_, Option<i64>>(0)
    })
    .ok()
    .flatten()
    .unwrap_or(0)
}

/// Back up an existing older database. Returns the copy's path when one was
/// made; an error means the upgrade must not start.
pub fn before_upgrade(conn: &Connection, database: &Path, latest: i64) -> Result<Option<PathBuf>> {
    let target = path_for(database);
    let current = version(conn);
    if current == 0 || current >= latest {
        remove_expired(&target, KEEP_FOR);
        return Ok(None);
    }
    let partial = database.with_extension("db.pre-upgrade.partial");
    let _ = std::fs::remove_file(&partial);
    let name = partial
        .to_str()
        .ok_or_else(|| anyhow!("Database path is not valid text"))?;
    let made = conn
        .execute("VACUUM INTO ?1", [name])
        .context("Could not back up the database before upgrading; check free disk space")
        .and_then(|_| verify(&partial, current));
    if let Err(error) = made {
        let _ = std::fs::remove_file(&partial);
        return Err(error);
    }
    std::fs::rename(&partial, &target)?;
    Ok(Some(target))
}

fn verify(copy: &Path, expected: i64) -> Result<()> {
    // Validating the FTS5 index needs a writable connection.
    let conn = Connection::open(copy)?;
    let check: String = conn.query_row("PRAGMA integrity_check", [], |row| row.get(0))?;
    if check != "ok" || version(&conn) != expected {
        return Err(anyhow!(
            "The database backup did not pass its integrity check: {check}"
        ));
    }
    Ok(())
}

fn remove_expired(copy: &Path, keep_for: Duration) {
    let expired = std::fs::metadata(copy)
        .and_then(|meta| meta.modified())
        .is_ok_and(|modified| modified.elapsed().is_ok_and(|age| age >= keep_for));
    if expired {
        let _ = std::fs::remove_file(copy);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Folder(PathBuf);
    impl Folder {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!("vp_backup_{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }
    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn older_database_is_copied_and_restorable_then_expires() {
        let folder = Folder::new();
        let database = folder.0.join("voicepartner.db");
        let conn = Connection::open(&database).unwrap();
        crate::db::migrations::run(&conn).unwrap();
        crate::db::set_setting(&conn, "companion_name", "Before").unwrap();

        // Already current: nothing to copy.
        assert!(before_upgrade(&conn, &database, 10).unwrap().is_none());

        let copy = before_upgrade(&conn, &database, 11).unwrap().unwrap();
        crate::db::set_setting(&conn, "companion_name", "After").unwrap();
        let restored = Connection::open(&copy).unwrap();
        assert_eq!(
            crate::db::get_setting(&restored, "companion_name").as_deref(),
            Some("Before")
        );
        drop(restored);
        // A second attempt replaces the first copy.
        assert!(before_upgrade(&conn, &database, 11).unwrap().is_some());

        remove_expired(&copy, KEEP_FOR);
        assert!(copy.exists());
        remove_expired(&copy, Duration::ZERO);
        assert!(!copy.exists());
    }

    #[test]
    fn new_database_needs_no_backup() {
        let folder = Folder::new();
        let database = folder.0.join("new.db");
        let conn = Connection::open(&database).unwrap();
        assert!(before_upgrade(&conn, &database, 10).unwrap().is_none());
        assert!(!path_for(&database).exists());
    }
}
