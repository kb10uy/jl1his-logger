pub mod backup;

use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use sqlx::{
    migrate::{Migrate, MigrateError, Migrator},
    sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePool, SqlitePoolOptions, SqliteSynchronous},
};
use time::{OffsetDateTime, UtcOffset, macros::format_description};
use uuid::Uuid;

pub type Db = SqlitePool;

pub static MIGRATOR: Migrator = sqlx::migrate!();

const MMAP_BYTES: u32 = 256 * 1024 * 1024;

#[derive(Debug, thiserror::Error)]
pub enum DbError {
    #[error("failed to create {}: {source}", path.display())]
    CreateDir { path: PathBuf, source: std::io::Error },
    #[error("{} is not valid UTF-8", path.display())]
    NonUtf8Path { path: PathBuf },
    #[error("migrations {0:?} are pending; run the migrate subcommand first")]
    Pending(Vec<i64>),
    #[error("database error: {0}")]
    Sqlx(#[from] sqlx::Error),
    #[error("migration error: {0}")]
    Migrate(#[from] MigrateError),
}

pub fn now() -> String {
    timestamp(OffsetDateTime::now_utc())
}

pub fn timestamp(time: OffsetDateTime) -> String {
    time.to_offset(UtcOffset::UTC)
        .format(format_description!("[year]-[month]-[day]T[hour]:[minute]:[second]Z"))
        .expect("a UTC time formats")
}

pub fn today() -> String {
    OffsetDateTime::now_utc()
        .format(format_description!("[year][month][day]"))
        .expect("a date formats")
}

pub fn new_id() -> String {
    Uuid::now_v7().to_string()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MigrationStatus {
    pub applied: Vec<i64>,
    pub pending: Vec<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Migrated {
    pub applied: Vec<i64>,
    pub snapshot: Option<PathBuf>,
}

pub async fn open(path: &Path) -> Result<Db, DbError> {
    if let Some(dir) = parent(path) {
        create_dir(dir)?;
    }
    let options = SqliteConnectOptions::new()
        .filename(path)
        .create_if_missing(true)
        .journal_mode(SqliteJournalMode::Wal)
        .foreign_keys(true)
        .synchronous(SqliteSynchronous::Normal)
        .busy_timeout(Duration::from_secs(5))
        .pragma("mmap_size", MMAP_BYTES.to_string())
        .optimize_on_close(true, None);
    Ok(SqlitePoolOptions::new().connect_with(options).await?)
}

pub async fn migration_status(db: &Db) -> Result<MigrationStatus, DbError> {
    status_with(&MIGRATOR, db).await
}

pub async fn migrate(db: &Db, snapshot_dir: &Path) -> Result<Migrated, DbError> {
    migrate_with(&MIGRATOR, db, snapshot_dir).await
}

pub async fn require_migrated(db: &Db) -> Result<(), DbError> {
    match migration_status(db).await?.pending {
        pending if pending.is_empty() => Ok(()),
        pending => Err(DbError::Pending(pending)),
    }
}

async fn status_with(migrator: &Migrator, db: &Db) -> Result<MigrationStatus, DbError> {
    let mut conn = db.acquire().await?;
    conn.ensure_migrations_table(&migrator.table_name).await?;
    if let Some(version) = conn.dirty_version(&migrator.table_name).await? {
        return Err(MigrateError::Dirty(version).into());
    }
    let applied = conn.list_applied_migrations(&migrator.table_name).await?;
    let ups = || migrator.iter().filter(|m| m.migration_type.is_up_migration());
    for done in &applied {
        match ups().find(|m| m.version == done.version) {
            None => return Err(MigrateError::VersionMissing(done.version).into()),
            Some(m) if m.checksum != done.checksum => return Err(MigrateError::VersionMismatch(done.version).into()),
            Some(_) => {}
        }
    }
    let pending = ups()
        .map(|m| m.version)
        .filter(|v| !applied.iter().any(|done| done.version == *v))
        .collect();
    Ok(MigrationStatus {
        applied: applied.into_iter().map(|done| done.version).collect(),
        pending,
    })
}

async fn migrate_with(migrator: &Migrator, db: &Db, snapshot_dir: &Path) -> Result<Migrated, DbError> {
    let status = status_with(migrator, db).await?;
    let Some(&first) = status.pending.first() else {
        return Ok(Migrated {
            applied: vec![],
            snapshot: None,
        });
    };
    let snapshot = match status.applied.is_empty() {
        true => None,
        false => Some(snapshot(db, snapshot_dir, &format!("before-{first:04}")).await?),
    };
    migrator.run(db).await?;
    Ok(Migrated {
        applied: status.pending,
        snapshot,
    })
}

pub fn snapshot_dir(database: &Path) -> PathBuf {
    parent(database).unwrap_or(Path::new("")).join("snapshots")
}

pub async fn snapshot(db: &Db, dir: &Path, label: &str) -> Result<PathBuf, DbError> {
    create_dir(dir)?;
    let path = dir.join(format!("{}-{label}.db", file_stamp(OffsetDateTime::now_utc())));
    vacuum_into(db, &path).await?;
    Ok(path)
}

pub(crate) fn parent(path: &Path) -> Option<&Path> {
    path.parent().filter(|d| !d.as_os_str().is_empty())
}

pub(crate) fn file_stamp(time: OffsetDateTime) -> String {
    time.to_offset(UtcOffset::UTC)
        .format(format_description!("[year][month][day]T[hour][minute][second]Z"))
        .expect("a UTC time formats")
}

async fn vacuum_into(db: &Db, path: &Path) -> Result<(), DbError> {
    let target = path
        .to_str()
        .ok_or_else(|| DbError::NonUtf8Path { path: path.to_owned() })?;
    sqlx::query("VACUUM INTO ?").bind(target).execute(db).await?;
    Ok(())
}

fn create_dir(path: &Path) -> Result<(), DbError> {
    std::fs::create_dir_all(path).map_err(|source| DbError::CreateDir {
        path: path.to_owned(),
        source,
    })
}

#[cfg(test)]
mod tests {
    use std::borrow::Cow;

    use sqlx::{
        AssertSqlSafe, SqlSafeStr,
        migrate::{Migration, MigrationType},
    };
    use tempfile::TempDir;
    use time::macros::datetime;

    use super::*;

    async fn temp_db() -> (TempDir, Db) {
        let dir = tempfile::tempdir().unwrap();
        let db = open(&dir.path().join("data").join("test.db")).await.unwrap();
        (dir, db)
    }

    #[test]
    fn stamps_are_utc_to_the_second() {
        let time = datetime!(2026-11-18 22:55:06.801886700 +09:00);
        assert_eq!(timestamp(time), "2026-11-18T13:55:06Z");
        assert_eq!(file_stamp(time), "20261118T135506Z");
    }

    fn migration(version: i64, sql: &str) -> Migration {
        Migration::new(
            version,
            Cow::Borrowed("test"),
            MigrationType::Simple,
            AssertSqlSafe(sql.to_owned()).into_sql_str(),
            false,
        )
    }

    fn with_extra(extra: Migration) -> Migrator {
        let mut migrations: Vec<_> = MIGRATOR.iter().cloned().collect();
        migrations.push(extra);
        Migrator::with_migrations(migrations)
    }

    #[tokio::test]
    async fn sets_the_connection_pragmas() {
        let (_dir, db) = temp_db().await;
        let journal: String = sqlx::query_scalar("PRAGMA journal_mode").fetch_one(&db).await.unwrap();
        let foreign_keys: i64 = sqlx::query_scalar("PRAGMA foreign_keys").fetch_one(&db).await.unwrap();
        let busy_timeout: i64 = sqlx::query_scalar("PRAGMA busy_timeout").fetch_one(&db).await.unwrap();
        let synchronous: i64 = sqlx::query_scalar("PRAGMA synchronous").fetch_one(&db).await.unwrap();
        let mmap_size: i64 = sqlx::query_scalar("PRAGMA mmap_size").fetch_one(&db).await.unwrap();
        assert_eq!(
            (journal.as_str(), foreign_keys, busy_timeout, synchronous, mmap_size),
            ("wal", 1, 5000, 1, 256 * 1024 * 1024)
        );
    }

    #[tokio::test]
    async fn migrates_a_new_database_without_a_snapshot() {
        let (dir, db) = temp_db().await;
        let snapshots = dir.path().join("snapshots");
        let all: Vec<i64> = MIGRATOR.iter().map(|m| m.version).collect();

        let first = migrate(&db, &snapshots).await.unwrap();
        assert_eq!(first.applied, all);
        assert_eq!(first.snapshot, None);
        assert!(!snapshots.exists());

        let again = migrate(&db, &snapshots).await.unwrap();
        assert!(again.applied.is_empty());
        let status = migration_status(&db).await.unwrap();
        assert_eq!((status.applied, status.pending), (all, vec![]));
        require_migrated(&db).await.unwrap();
    }

    #[tokio::test]
    async fn names_the_pending_migrations() {
        let (_dir, db) = temp_db().await;
        let all: Vec<i64> = MIGRATOR.iter().map(|m| m.version).collect();
        let err = require_migrated(&db).await.unwrap_err();
        assert!(matches!(&err, DbError::Pending(pending) if *pending == all), "{err}");
        assert!(err.to_string().ends_with("run the migrate subcommand first"));
    }

    #[tokio::test]
    async fn upgrades_the_initial_schema_without_losing_export_rows() {
        let (dir, db) = temp_db().await;
        let initial = Migrator::with_migrations(vec![MIGRATOR.iter().next().unwrap().clone()]);
        initial.run(&db).await.unwrap();
        sqlx::raw_sql(
            "INSERT INTO users (id, callsign, role, created_at, updated_at)
             VALUES ('user', 'JL1HIS', 'admin', '2026-10-22T00:00:00Z', '2026-10-22T00:00:00Z');
             INSERT INTO logbooks (id, name, cursor_generation, created_at, updated_at)
             VALUES ('log', 'Club', 'generation', '2026-10-22T00:00:00Z', '2026-10-22T00:00:00Z');
             INSERT INTO stations (id, logbook_id, wavelog_id, name, callsign, fields, created_at, updated_at)
             VALUES ('station', 'log', 7, 'Home', 'JL1HIS', json_object('MY_CITY', 'Minato', 'MY_RIG', 'IC-705', 'TX_PWR', '5'),
                     '2026-10-22T00:00:00Z', '2026-10-22T00:00:00Z');
             INSERT INTO api_tokens (id, user_id, kind, name, token_hash, created_at)
             VALUES ('native', 'user', 'native', 'logger', X'01', '2026-10-22T00:00:00Z'),
                    ('wl2', 'user', 'wl2', 'grayline', X'02', '2026-10-22T00:00:00Z');
             INSERT INTO api_token_scopes (token_id, logbook_id) VALUES ('native', 'log'), ('wl2', 'log');
             INSERT INTO qsos (
                 id, logbook_id, station_id, seq, updated_seq, revision, created_by, created_at,
                 updated_by, updated_at, call, qso_date, time_on, band, mode, station_callsign, call_base, qso_time
             ) VALUES (
                 'qso', 'log', 'station', 1, 1, 3, 'user', '2026-10-22T00:00:00Z',
                 'user', '2026-10-22T00:00:00Z', 'JA1XYZ', '20261022', '0000', '40m', 'CW', 'JL1HIS', 'JA1XYZ', 1792627200
             );
             INSERT INTO export_batches (id, logbook_id, kind, created_by, created_at, applied_at)
             VALUES ('batch', 'log', 'eqsl', 'user', '2026-10-22T00:00:00Z', '2026-10-22T01:00:00Z');
             INSERT INTO export_batch_qsos (logbook_id, batch_id, qso_id, revision)
             VALUES ('log', 'batch', 'qso', 2);
             INSERT INTO reference_versions (kind, version, checksum, updated_at)
             VALUES ('cty', '20261022', X'abcd', '2026-10-22T00:00:00Z'),
                    ('subdivisions', '2026-10-23', X'01', '2026-10-23T00:00:00Z'),
                    ('parks', '2026-10', X'ef', '2026-10-22T00:00:00Z');
             INSERT INTO sessions (token_hash, user_id, created_at, expires_at)
             VALUES (X'01', 'user', '2026-10-22T00:00:00Z', '2099-01-01T00:00:00Z');",
        )
        .execute(&db)
        .await
        .unwrap();

        let migrated = migrate(&db, &dir.path().join("snapshots")).await.unwrap();
        assert_eq!(
            migrated.applied,
            [2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20]
        );
        assert!(migrated.snapshot.unwrap().is_file());
        let foreign_keys: i64 = sqlx::query_scalar("PRAGMA foreign_keys").fetch_one(&db).await.unwrap();
        assert_eq!(foreign_keys, 1);
        let tokens: Vec<(String, String)> = sqlx::query_as(
            "SELECT t.id, s.logbook_id FROM api_tokens t JOIN api_token_scopes s ON s.token_id = t.id ORDER BY t.id",
        )
        .fetch_all(&db)
        .await
        .unwrap();
        assert_eq!(tokens, [("native".to_owned(), "log".to_owned())]);
        let session: (String, Vec<u8>, String, Option<String>) =
            sqlx::query_as("SELECT id, token_hash, last_used_at, user_agent FROM sessions")
                .fetch_one(&db)
                .await
                .unwrap();
        assert_eq!(session.0.len(), 32);
        assert_eq!(
            (session.1, session.2.as_str(), session.3),
            (vec![1], "2026-10-22T00:00:00Z", None)
        );
        let batch: (String, String, String, String, String, Option<String>) =
            sqlx::query_as("SELECT id, logbook_id, kind, created_by, created_at, applied_at FROM export_batches")
                .fetch_one(&db)
                .await
                .unwrap();
        assert_eq!(
            batch,
            (
                "batch".into(),
                "log".into(),
                "eqsl".into(),
                "user".into(),
                "2026-10-22T00:00:00Z".into(),
                Some("2026-10-22T01:00:00Z".into())
            )
        );
        let station: (String, String, String) = sqlx::query_as("SELECT id, callsign, fields FROM stations")
            .fetch_one(&db)
            .await
            .unwrap();
        assert_eq!(
            station,
            ("station".into(), "JL1HIS".into(), r#"{"MY_CITY":"Minato"}"#.into())
        );
        let qso: (String, i64, Option<String>) = sqlx::query_as("SELECT id, revision, instrument_id FROM qsos")
            .fetch_one(&db)
            .await
            .unwrap();
        assert_eq!(qso, ("qso".into(), 3, None));
        let target: (String, String, String, i64) =
            sqlx::query_as("SELECT logbook_id, batch_id, qso_id, revision FROM export_batch_qsos")
                .fetch_one(&db)
                .await
                .unwrap();
        assert_eq!(target, ("log".into(), "batch".into(), "qso".into(), 2));
        let references: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM reference_versions")
            .fetch_one(&db)
            .await
            .unwrap();
        assert_eq!(references, 0);
        assert!(
            sqlx::query("PRAGMA foreign_key_check")
                .fetch_all(&db)
                .await
                .unwrap()
                .is_empty()
        );
        for sql in [
            "UPDATE export_batches SET kind = 'unknown' WHERE id = 'batch'",
            "INSERT INTO reference_versions (kind, version, updated_at) VALUES ('parks', '1', 'now')",
            "INSERT INTO reference_versions (kind, version, updated_at) VALUES ('dxcc', '1', 'now')",
            "INSERT INTO reference_versions (kind, version, updated_at) VALUES ('subdivisions', '1', 'now')",
            "UPDATE export_batch_qsos SET batch_id = 'missing' WHERE batch_id = 'batch'",
            "UPDATE export_batch_qsos SET qso_id = 'missing' WHERE qso_id = 'qso'",
            "UPDATE qsos SET instrument_id = 'missing' WHERE id = 'qso'",
        ] {
            assert!(sqlx::query(sql).execute(&db).await.is_err(), "{sql}");
        }
        sqlx::query("DELETE FROM export_batches WHERE id = 'batch'")
            .execute(&db)
            .await
            .unwrap();
        let remaining: i64 = sqlx::query_scalar("SELECT count(*) FROM export_batch_qsos")
            .fetch_one(&db)
            .await
            .unwrap();
        assert_eq!(remaining, 0);
    }

    #[tokio::test]
    async fn snapshots_before_applying_to_an_existing_schema() {
        let (dir, db) = temp_db().await;
        let snapshots = dir.path().join("snapshots");
        migrate(&db, &snapshots).await.unwrap();
        sqlx::query(
            "INSERT INTO users (id, callsign, role, created_at, updated_at)              VALUES ('k', 'JA1K', 'user', '2026-10-22T00:00:00Z', '2026-10-22T00:00:00Z')",
        )
            .execute(&db)
            .await
            .unwrap();

        let migrator = with_extra(migration(9999, "CREATE TABLE added (x INTEGER)"));
        let migrated = migrate_with(&migrator, &db, &snapshots).await.unwrap();
        assert_eq!(migrated.applied, vec![9999]);
        let snapshot = migrated.snapshot.unwrap();
        assert!(snapshot.to_str().unwrap().ends_with("-before-9999.db"));

        let old = open(&snapshot).await.unwrap();
        let value: String = sqlx::query_scalar("SELECT callsign FROM users WHERE id = 'k'")
            .fetch_one(&old)
            .await
            .unwrap();
        let added: i64 = sqlx::query_scalar("SELECT count(*) FROM sqlite_schema WHERE name = 'added'")
            .fetch_one(&old)
            .await
            .unwrap();
        assert_eq!((value.as_str(), added), ("JA1K", 0));
    }

    #[tokio::test]
    async fn refuses_an_edited_migration_before_snapshotting() {
        let (dir, db) = temp_db().await;
        let snapshots = dir.path().join("snapshots");
        migrate(&db, &snapshots).await.unwrap();

        let mut migrations: Vec<_> = MIGRATOR.iter().cloned().collect();
        migrations[0] = migration(migrations[0].version, "CREATE TABLE edited (x INTEGER)");
        migrations.push(migration(9999, "CREATE TABLE added (x INTEGER)"));
        let edited = Migrator::with_migrations(migrations);

        let err = migrate_with(&edited, &db, &snapshots).await.unwrap_err();
        assert!(
            matches!(err, DbError::Migrate(MigrateError::VersionMismatch(1))),
            "{err}"
        );
        assert!(!snapshots.exists());
    }

    #[tokio::test]
    async fn refuses_a_database_from_a_newer_binary() {
        let (dir, db) = temp_db().await;
        let newer = with_extra(migration(9999, "CREATE TABLE added (x INTEGER)"));
        migrate_with(&newer, &db, &dir.path().join("snapshots")).await.unwrap();

        let err = migration_status(&db).await.unwrap_err();
        assert!(
            matches!(err, DbError::Migrate(MigrateError::VersionMissing(9999))),
            "{err}"
        );
    }
}
