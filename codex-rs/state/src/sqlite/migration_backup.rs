//! Consistent copies of existing runtime databases before a schema upgrade.
//!
//! A runtime home created by an earlier build must be migrated forward with a
//! backup, never silently reset. Before an existing database (one that already
//! records applied migrations) applies a migration it has not seen, the open
//! path takes a `VACUUM INTO` snapshot under
//! `<sqlite_home>/db-migration-backups/<stamp>/<file>`. The snapshot is a
//! transactionally consistent copy, including WAL content. If it cannot be
//! taken, the database is not migrated.

use sqlx::AssertSqlSafe;
use sqlx::SqlitePool;
use sqlx::migrate::Migrator;
use std::collections::HashSet;
use std::path::Path;
use std::path::PathBuf;

pub(crate) const MIGRATION_BACKUP_DIR_NAME: &str = "db-migration-backups";

/// Return the backup path when a backup was taken, `None` when the database is
/// new or already current.
pub(super) async fn backup_before_pending_migrations(
    pool: &SqlitePool,
    migrator: &Migrator,
    db_path: &Path,
) -> anyhow::Result<Option<PathBuf>> {
    let has_history: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?)",
    )
    .bind(migrator.table_name.as_ref())
    .fetch_one(pool)
    .await?;
    if !has_history {
        return Ok(None);
    }
    let applied: Vec<i64> = sqlx::query_scalar(AssertSqlSafe(format!(
        "SELECT version FROM {} WHERE success = 1",
        migrator.table_name
    )))
    .fetch_all(pool)
    .await?;
    if applied.is_empty() {
        return Ok(None);
    }
    let applied: HashSet<i64> = applied.into_iter().collect();
    if migrator
        .iter()
        .all(|migration| applied.contains(&migration.version))
    {
        return Ok(None);
    }

    let sqlite_home = db_path.parent().ok_or_else(|| {
        anyhow::anyhow!(
            "database path has no parent directory: {}",
            db_path.display()
        )
    })?;
    let file_name = db_path
        .file_name()
        .ok_or_else(|| anyhow::anyhow!("database path has no file name: {}", db_path.display()))?;
    let backup_dir = create_unique_dir(&sqlite_home.join(MIGRATION_BACKUP_DIR_NAME)).await?;
    let backup_path = backup_dir.join(file_name);
    let backup_path_text = backup_path.to_str().ok_or_else(|| {
        anyhow::anyhow!("backup path is not valid UTF-8: {}", backup_path.display())
    })?;
    sqlx::query("VACUUM INTO ?")
        .bind(backup_path_text)
        .execute(pool)
        .await?;
    tracing::info!(
        database = %db_path.display(),
        backup = %backup_path.display(),
        "backed up runtime database before applying pending migrations"
    );
    Ok(Some(backup_path))
}

async fn create_unique_dir(parent: &Path) -> std::io::Result<PathBuf> {
    tokio::fs::create_dir_all(parent).await?;
    let timestamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |duration| duration.as_secs());
    let mut sequence = 0_u32;
    loop {
        let dir = parent.join(format!("sqlite-{timestamp}-{sequence}"));
        match tokio::fs::create_dir(&dir).await {
            Ok(()) => return Ok(dir),
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => sequence += 1,
            Err(err) => return Err(err),
        }
    }
}

#[cfg(test)]
#[path = "old_home_compat_tests.rs"]
mod old_home_compat_tests;
