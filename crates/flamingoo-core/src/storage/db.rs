//! Dual SQLite connection pool setup (`writer = 1`, `reader = 4`) with WAL pragmas.

use std::path::Path;
use std::str::FromStr;
use std::time::Duration;

use chrono::{DateTime, SecondsFormat, Utc};
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous};
use sqlx::{Row, SqlitePool};

use crate::error::CoreError;

/// Formats a UTC timestamp in canonical ISO-8601 millisecond format for SQLite.
pub fn format_iso(dt: DateTime<Utc>) -> String {
    dt.to_rfc3339_opts(SecondsFormat::Millis, true)
}

/// Returns the current UTC timestamp formatted for SQLite storage.
pub fn now_iso() -> String {
    format_iso(Utc::now())
}

#[derive(Clone)]
pub struct Database {
    writer: SqlitePool,
    reader: SqlitePool,
}

impl Database {
    /// Opens SQLite at `db_path`, applies WAL pragmas, runs embedded migrations,
    /// and verifies `PRAGMA foreign_key_check` returns zero rows.
    pub async fn open(db_path: &Path) -> Result<Self, CoreError> {
        if let Some(parent) = db_path.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }
        let url = format!("sqlite://{}?mode=rwc", db_path.display());
        let opts = SqliteConnectOptions::from_str(&url)
            .map_err(|err| CoreError::Storage(format!("invalid sqlite url: {err}")))?
            .create_if_missing(true)
            .journal_mode(SqliteJournalMode::Wal)
            .synchronous(SqliteSynchronous::Normal)
            .foreign_keys(true)
            .busy_timeout(Duration::from_millis(5000))
            .pragma("temp_store", "MEMORY")
            .pragma("cache_size", "-16000")
            .pragma("wal_autocheckpoint", "1000");

        let writer = SqlitePoolOptions::new()
            .max_connections(1)
            .min_connections(1)
            .connect_with(opts.clone())
            .await?;

        let reader = SqlitePoolOptions::new()
            .max_connections(4)
            .min_connections(1)
            .connect_with(opts)
            .await?;

        sqlx::migrate!("../../migrations")
            .run(&writer)
            .await
            .map_err(|err| CoreError::Storage(format!("migration failed: {err}")))?;

        let fk_rows = sqlx::query("PRAGMA foreign_key_check")
            .fetch_all(&writer)
            .await?;
        if !fk_rows.is_empty() {
            return Err(CoreError::Storage(format!(
                "foreign key integrity check failed with {} violation(s)",
                fk_rows.len()
            )));
        }

        Ok(Self { writer, reader })
    }

    /// Single-connection pool for all writes and transactions.
    pub fn writer(&self) -> &SqlitePool {
        &self.writer
    }

    /// 4-connection pool for concurrent read-only queries under WAL mode.
    pub fn reader(&self) -> &SqlitePool {
        &self.reader
    }

    /// Checks whether the database accepts a trivial read/write health probe.
    pub async fn ping(&self) -> Result<(), CoreError> {
        let row = sqlx::query("SELECT 1 AS ok")
            .fetch_one(&self.reader)
            .await?;
        let ok: i64 = row.try_get("ok")?;
        if ok != 1 {
            return Err(CoreError::Storage("unexpected ping result".to_string()));
        }
        Ok(())
    }

    /// Closes both pools cleanly during graceful shutdown.
    pub async fn close(&self) {
        self.reader.close().await;
        self.writer.close().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn opens_migrates_and_checks_foreign_keys() {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(&dir.path().join("flamingoo.db"))
            .await
            .unwrap();
        db.ping().await.unwrap();
        let jm: String = sqlx::query_scalar("PRAGMA journal_mode")
            .fetch_one(db.reader())
            .await
            .unwrap();
        assert_eq!(jm.to_lowercase(), "wal");
        db.close().await;
    }
}
