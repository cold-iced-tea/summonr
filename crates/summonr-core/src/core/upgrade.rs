//! Upgrading the state database safely: refuse a binary older than the
//! database, back the database up before any migration, and migrate with no
//! core running (`summonr core migrate`).

use super::*;
use std::io::Read;

/// Who wrote this database last, as recorded in `core_meta`: the build label
/// when the writer recorded one, else its crate version.
pub(super) fn recorded_writer(db: &Connection) -> rusqlite::Result<Option<String>> {
    let build = recorded_meta(db, "last_written_build")?;
    let version = recorded_writer_version(db)?;
    // A build counts only alongside the version it belongs to: a writer that
    // records only a version (older releases) leaves a stale build behind.
    Ok(match (build, version) {
        (Some(build), Some(version)) if build.split(['-', '+']).next() == Some(version.as_str()) => Some(build),
        (_, Some(version)) => Some(format!("{version} (build not recorded)")),
        (_, None) => None,
    })
}

fn recorded_meta(db: &Connection, key: &str) -> rusqlite::Result<Option<String>> {
    let has_meta: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='core_meta')",
        [],
        |row| row.get(0),
    )?;
    if !has_meta {
        return Ok(None);
    }
    db.query_row("SELECT value FROM core_meta WHERE key=?1", [key], |row| row.get(0))
        .optional()
}

/// Record this binary as the database's writer (version and build).
pub(super) fn record_writer(db: &Connection) -> Result<(), String> {
    for (key, value) in [
        ("last_written_version", env!("CARGO_PKG_VERSION").to_string()),
        ("last_written_build", crate::build_info::label()),
    ] {
        db.execute(
            "INSERT INTO core_meta (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value=excluded.value",
            params![key, value],
        )
        .map_err(|e| format!("cannot record the database writer version: {e}"))?;
    }
    Ok(())
}

/// The error for a database newer than this binary. It names both builds:
/// the database's last writer and the binary that is refusing.
pub(super) fn newer_schema_error(db: &Connection, current: i64) -> String {
    let writer = recorded_writer(db).ok().flatten();
    format!(
        "state database schema version {current} (writer version {}) is newer than schema version {SCHEMA_VERSION} supported by binary {}; refusing to read it with an older binary\nnext: {}",
        writer.as_deref().unwrap_or("unknown"),
        crate::build_info::label(),
        crate::rpc::VERSION_FIX,
    )
}

fn user_version(db: &Connection) -> Result<i64, String> {
    db.pragma_query_value(None, "user_version", |row| row.get(0))
        .map_err(|e| format!("cannot read the state database schema version: {e}"))
}

/// Before any migration, copy the database to `state/backups/`. Returns the
/// backup's path, or `None` when nothing will be migrated (a new database or
/// one already at this binary's schema). Refuses a database newer than this
/// binary before copying anything.
pub(super) fn backup_before_migration(db: &Connection, paths: &Paths) -> Result<Option<PathBuf>, String> {
    let current = user_version(db)?;
    if current > SCHEMA_VERSION {
        return Err(newer_schema_error(db, current));
    }
    if current == 0 || current == SCHEMA_VERSION {
        return Ok(None);
    }
    let dir = paths.state.join("backups");
    ensure_private_dir(&dir)?;
    let writer = recorded_writer(db)
        .ok()
        .flatten()
        .unwrap_or_else(|| "unknown".into());
    let writer: String = writer
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '+') { c } else { '_' })
        .collect();
    let path = dir.join(format!("summonr-schema{current}-{writer}-{}.db", now_ms()));
    // Create the file ourselves (owner-only, never through a symlink), then
    // let SQLite fill it: VACUUM INTO accepts an existing empty file.
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&path)
        .map_err(|e| format!("cannot create the backup {}: {e}", path.display()))?;
    let target = path
        .to_str()
        .ok_or_else(|| format!("backup path is not UTF-8: {}", path.display()))?;
    db.execute("VACUUM INTO ?1", [target])
        .map_err(|e| format!("cannot back up the state database to {target}: {e}"))?;
    let copy = Connection::open_with_flags(&path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
        .map_err(|e| format!("cannot open the backup {target}: {e}"))?;
    let copied = user_version(&copy)?;
    let check: String = copy
        .query_row("PRAGMA quick_check", [], |row| row.get(0))
        .map_err(|e| format!("cannot check the backup {target}: {e}"))?;
    if copied != current || check != "ok" {
        return Err(format!(
            "the backup {target} did not verify (schema {copied}, check {check}); nothing was migrated"
        ));
    }
    Ok(Some(path))
}

fn ensure_private_dir(dir: &Path) -> Result<(), String> {
    use std::os::unix::fs::DirBuilderExt;
    match std::fs::symlink_metadata(dir) {
        Ok(meta) if meta.file_type().is_dir() => Ok(()),
        Ok(_) => Err(format!("{} exists and is not a directory", dir.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => std::fs::DirBuilder::new()
            .mode(0o700)
            .create(dir)
            .map_err(|e| format!("cannot create {}: {e}", dir.display())),
        Err(e) => Err(format!("cannot stat {}: {e}", dir.display())),
    }
}

/// What `summonr core migrate` did.
#[derive(Debug, Clone, serde::Serialize)]
pub struct MigrateReport {
    pub database: String,
    pub from: i64,
    pub to: i64,
    pub previous_writer: Option<String>,
    pub writer: String,
    pub backup: Option<String>,
}

/// Migrate the state database with no core running: refuse a newer
/// database, back up before migrating, migrate, check, and record this
/// binary as the writer. Holds the core lock throughout, so no core can
/// start against a half-done upgrade.
pub fn migrate_offline(paths: &Paths) -> Result<MigrateReport, String> {
    let db_path = paths.db();
    if !db_path.try_exists().map_err(|e| format!("cannot locate the state database: {e}"))? {
        return Err(format!("no state database at {}; nothing to migrate", db_path.display()));
    }
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(paths.state.join("core.lock"))
        .map_err(|e| format!("cannot open the core lock: {e}"))?;
    if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        return Err("a core is running on this state directory; stop it first (`summonr core stop`, or `systemctl stop` its unit)".into());
    }
    let cfg = crate::util::load_config(paths)?;
    let mut db = Connection::open(&db_path).map_err(|e| format!("cannot open the state database: {e}"))?;
    // Refuse a newer database before anything (even the journal mode) is written.
    let from = user_version(&db)?;
    if from > SCHEMA_VERSION {
        return Err(newer_schema_error(&db, from));
    }
    db.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL;")
        .map_err(|e| startup_recovery(format!("cannot initialize state database: {e}")))?;
    let previous_writer = recorded_writer(&db).ok().flatten();
    let backup = backup_before_migration(&db, paths)?;
    let key = load_or_create_core_key(paths)?;
    schema::migrate_schema(&mut db, &key, &cfg)?;
    let to = user_version(&db)?;
    if to != SCHEMA_VERSION {
        return Err(format!("migration ended at schema {to}, expected {SCHEMA_VERSION}"));
    }
    record_writer(&db)?;
    drop(lock);
    Ok(MigrateReport {
        database: db_path.display().to_string(),
        from,
        to,
        previous_writer,
        writer: crate::build_info::label(),
        backup: backup.map(|p| p.display().to_string()),
    })
}

/// Read a state database's schema version from its file header, without
/// SQLite: nothing is written and no `-wal`/`-shm` file is created, so this
/// is safe on another user's database (for example as root before an
/// install). `None` when there is no database. A crashed core may leave a
/// newer version in the WAL; the core's own check at startup still applies.
pub fn state_schema_from_header(db_path: &Path) -> Result<Option<i64>, String> {
    let file = match std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(db_path)
    {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("cannot read {}: {e}", db_path.display())),
    };
    let meta = file.metadata().map_err(|e| format!("cannot read {}: {e}", db_path.display()))?;
    if !meta.is_file() {
        return Err(format!("{} is not a regular file", db_path.display()));
    }
    if meta.len() == 0 {
        return Ok(Some(0));
    }
    let mut header = [0u8; 100];
    file.take(100)
        .read_exact(&mut header)
        .map_err(|e| format!("cannot read the header of {}: {e}", db_path.display()))?;
    if &header[..16] != b"SQLite format 3\0" {
        return Err(format!("{} is not an SQLite database", db_path.display()));
    }
    let v = i32::from_be_bytes([header[60], header[61], header[62], header[63]]);
    Ok(Some(i64::from(v)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn home() -> (std::path::PathBuf, Paths) {
        let dir = std::env::temp_dir().join(format!("summonr-upgrade-{}", new_id("t")));
        let paths = Paths { runtime: dir.join("run"), state: dir.join("state"), config: dir.join("config") };
        for d in [&paths.runtime, &paths.state, &paths.config] {
            std::fs::create_dir_all(d).unwrap();
        }
        (dir, paths)
    }

    /// A database as an older release left it: schema 16 tables are not
    /// needed for this check, only the version and the writer.
    fn old_database(paths: &Paths, version: i64, writer: &str) {
        let db = Connection::open(paths.db()).unwrap();
        db.execute_batch(
            "CREATE TABLE core_meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
             CREATE TABLE marker (v INTEGER);
             INSERT INTO marker VALUES (42);",
        )
        .unwrap();
        db.execute("INSERT INTO core_meta VALUES ('last_written_version', ?1)", [writer]).unwrap();
        db.pragma_update(None, "user_version", version).unwrap();
    }

    #[test]
    fn header_read_matches_sqlite_and_writes_nothing() {
        let (dir, paths) = home();
        assert_eq!(state_schema_from_header(&paths.db()).unwrap(), None);
        old_database(&paths, 19, "0.5.0");
        assert_eq!(state_schema_from_header(&paths.db()).unwrap(), Some(19));
        let names: Vec<_> = std::fs::read_dir(&paths.state).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(names.len(), 1, "only the database itself: {names:?}");
        std::fs::write(paths.state.join("not.db"), b"hello, this is not sqlite at all, not at all, not at all, not at all, not at all, not at all").unwrap();
        assert!(state_schema_from_header(&paths.state.join("not.db")).is_err());
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A real database one schema behind: build the current schema, then undo
    /// migration 21 (drop one of its columns) and set the version back.
    fn one_schema_behind(paths: &Paths) {
        drop(Connection::open(paths.db()).unwrap());
        let fresh = migrate_offline(paths).expect("create the current schema");
        assert_eq!((fresh.from, fresh.backup.as_deref()), (0, None), "a new database needs no backup");
        let db = Connection::open(paths.db()).unwrap();
        db.execute_batch(
            "ALTER TABLE petitions DROP COLUMN sealed_digest;
             CREATE TABLE marker (v INTEGER);
             INSERT INTO marker VALUES (42);
             UPDATE core_meta SET value='0.5.0' WHERE key='last_written_version';
             DELETE FROM core_meta WHERE key='last_written_build';",
        )
        .unwrap();
        db.pragma_update(None, "user_version", SCHEMA_VERSION - 1).unwrap();
    }

    fn has_column(db: &Connection, table: &str, column: &str) -> bool {
        let mut q = db.prepare(&format!("PRAGMA table_info({table})")).unwrap();
        let names: Vec<String> = q.query_map([], |r| r.get(1)).unwrap().map(Result::unwrap).collect();
        names.iter().any(|n| n == column)
    }

    #[test]
    fn migrate_backs_up_before_migrating() {
        let (dir, paths) = home();
        one_schema_behind(&paths);
        let report = migrate_offline(&paths).expect("migrate");
        assert_eq!(report.from, SCHEMA_VERSION - 1);
        assert_eq!(report.to, SCHEMA_VERSION);
        assert_eq!(report.previous_writer.as_deref(), Some("0.5.0 (build not recorded)"));
        let backup = PathBuf::from(report.backup.expect("a backup"));
        assert!(backup.starts_with(paths.state.join("backups")));
        assert!(backup.file_name().unwrap().to_str().unwrap().starts_with(&format!("summonr-schema{}-0.5.0", SCHEMA_VERSION - 1)));
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&backup).unwrap().permissions().mode() & 0o777, 0o600);
            assert_eq!(std::fs::metadata(paths.state.join("backups")).unwrap().permissions().mode() & 0o777, 0o700);
        }
        // The backup holds the database as it was before any migration step ran.
        let copy = Connection::open(&backup).unwrap();
        assert_eq!(user_version(&copy).unwrap(), SCHEMA_VERSION - 1);
        let marker: i64 = copy.query_row("SELECT v FROM marker", [], |r| r.get(0)).unwrap();
        assert_eq!(marker, 42);
        assert!(!has_column(&copy, "petitions", "sealed_digest"), "the backup must predate migration 21");
        // The live database is migrated and names this binary as its writer.
        let db = Connection::open(paths.db()).unwrap();
        assert_eq!(user_version(&db).unwrap(), SCHEMA_VERSION);
        assert!(has_column(&db, "petitions", "sealed_digest"));
        assert_eq!(recorded_writer(&db).unwrap(), Some(crate::build_info::label()));
        // Nothing left to migrate: no second backup.
        drop(db);
        let again = migrate_offline(&paths).unwrap();
        assert_eq!(again.backup, None);
        assert_eq!(std::fs::read_dir(paths.state.join("backups")).unwrap().count(), 1);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn core_start_backs_up_before_migrating() {
        let (dir, paths) = home();
        one_schema_behind(&paths);
        let core = Core::open(paths.clone()).expect("core opens and migrates");
        drop(core);
        let backups: Vec<_> = std::fs::read_dir(paths.state.join("backups")).unwrap().map(|e| e.unwrap().path()).collect();
        assert_eq!(backups.len(), 1, "{backups:?}");
        let copy = Connection::open(&backups[0]).unwrap();
        assert_eq!(user_version(&copy).unwrap(), SCHEMA_VERSION - 1);
        assert!(!has_column(&copy, "petitions", "sealed_digest"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn migrate_refuses_a_newer_database_and_names_both_builds() {
        let (dir, paths) = home();
        old_database(&paths, SCHEMA_VERSION + 1, "9.9.9");
        {
            let db = Connection::open(paths.db()).unwrap();
            db.execute("INSERT INTO core_meta VALUES ('last_written_build', '9.9.9+abcdef123456')", []).unwrap();
        }
        let before = crate::util::sha256_hex(&std::fs::read(paths.db()).unwrap());
        let err = migrate_offline(&paths).unwrap_err();
        assert!(err.contains(&format!("schema version {}", SCHEMA_VERSION + 1)), "{err}");
        assert!(err.contains("9.9.9+abcdef123456"), "names the writer's build: {err}");
        assert!(err.contains(&crate::build_info::label()), "names this binary's build: {err}");
        assert!(err.contains("refusing"), "{err}");
        assert!(!paths.state.join("backups").exists(), "no backup for a refused downgrade");
        let db = Connection::open(paths.db()).unwrap();
        assert_eq!(user_version(&db).unwrap(), SCHEMA_VERSION + 1);
        assert!(crate::util::sha256_hex(&std::fs::read(paths.db()).unwrap()) == before, "the refused database is untouched");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn migrate_refuses_while_a_core_holds_the_lock() {
        let (dir, paths) = home();
        old_database(&paths, SCHEMA_VERSION - 1, "0.5.0");
        let held = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(paths.state.join("core.lock"))
            .unwrap();
        assert_eq!(unsafe { libc::flock(held.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) }, 0);
        let err = migrate_offline(&paths).unwrap_err();
        assert!(err.contains("a core is running"), "{err}");
        assert!(!paths.state.join("backups").exists());
        drop(held);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Changing `SCHEMA_VERSION` requires a crate version bump. Each entry is
    /// a schema version and the first crate version that shipped it. When the
    /// schema changes, add an entry with a crate version newer than the last
    /// one; the crate version must be at least that new.
    const SCHEMA_RELEASES: &[(i64, &str)] = &[(7, "0.4.0"), (16, "0.5.0"), (21, "0.6.0")];

    fn semver(v: &str) -> (u64, u64, u64) {
        let core = v.split(['-', '+']).next().unwrap();
        let mut it = core.split('.').map(|p| p.parse::<u64>().expect("numeric version"));
        (it.next().unwrap(), it.next().unwrap(), it.next().unwrap())
    }

    #[test]
    fn schema_changes_bump_the_crate_version() {
        check_schema_releases(SCHEMA_RELEASES, SCHEMA_VERSION, env!("CARGO_PKG_VERSION")).unwrap();
    }

    fn check_schema_releases(table: &[(i64, &str)], schema: i64, crate_version: &str) -> Result<(), String> {
        let &(last_schema, last_version) = table.last().ok_or("empty table")?;
        if last_schema != schema {
            return Err(format!(
                "SCHEMA_VERSION is {schema} but SCHEMA_RELEASES ends at {last_schema}: bump the workspace version in Cargo.toml and add ({schema}, \"<new version>\")"
            ));
        }
        for pair in table.windows(2) {
            if pair[1].0 <= pair[0].0 || semver(pair[1].1) <= semver(pair[0].1) {
                return Err(format!(
                    "schema {} needs a crate version newer than {} (schema {}), got {}",
                    pair[1].0, pair[0].1, pair[0].0, pair[1].1
                ));
            }
        }
        if semver(crate_version) < semver(last_version) {
            return Err(format!(
                "schema {schema} ships in {last_version}, but the crate version is {crate_version}: bump the workspace version"
            ));
        }
        Ok(())
    }

    #[test]
    fn schema_release_check_catches_a_schema_bump_without_a_version_bump() {
        let table = SCHEMA_RELEASES;
        // Schema moved on, table not updated.
        assert!(check_schema_releases(table, 22, "0.6.0").is_err());
        // Table updated with the same crate version as the previous schema.
        assert!(check_schema_releases(&[(16, "0.5.0"), (21, "0.5.0")], 21, "0.5.0").is_err());
        // Table names a newer version, but the crate was not bumped.
        assert!(check_schema_releases(&[(16, "0.5.0"), (21, "0.6.0")], 21, "0.5.0").is_err());
        // Bumped properly; later releases without a schema change are fine.
        assert!(check_schema_releases(&[(16, "0.5.0"), (21, "0.6.0")], 21, "0.6.0").is_ok());
        assert!(check_schema_releases(&[(16, "0.5.0"), (21, "0.6.0")], 21, "0.6.3").is_ok());
    }
}
