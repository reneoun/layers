//! Size history. Databases do not keep one, so layers records snapshots in a
//! small SQLite file of its own: per database, the total size, and per table
//! its size and estimated rows. Never row data.

use crate::storage::{self, TableSize};
use sqlx::sqlite::{SqliteConnectOptions, SqlitePool, SqlitePoolOptions};
use sqlx::{AssertSqlSafe, Row};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS snapshot (
    id INTEGER PRIMARY KEY,
    conn TEXT NOT NULL,
    db TEXT NOT NULL,
    at INTEGER NOT NULL,
    total INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS snapshot_at ON snapshot (conn, db, at);
CREATE TABLE IF NOT EXISTS snapshot_table (
    snapshot INTEGER NOT NULL REFERENCES snapshot (id) ON DELETE CASCADE,
    schema TEXT NOT NULL,
    name TEXT NOT NULL,
    bytes INTEGER NOT NULL,
    rows INTEGER,
    PRIMARY KEY (snapshot, schema, name)
) WITHOUT ROWID;
";

/// The history file. It is created on the first snapshot, never on a read.
pub struct Store {
    path: PathBuf,
    pool: tokio::sync::OnceCell<SqlitePool>,
}

/// The default place: `$XDG_DATA_HOME/layers/history.sqlite`, else
/// `~/.local/share/layers/history.sqlite`.
pub fn default_path() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_DATA_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")))?;
    Some(base.join("layers").join("history.sqlite"))
}

pub fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// One recorded point.
#[derive(Clone, Debug, PartialEq)]
pub struct Point {
    pub at: i64,
    pub total: i64,
}

impl Store {
    pub fn new(path: impl Into<PathBuf>) -> Store {
        Store {
            path: path.into(),
            pool: tokio::sync::OnceCell::new(),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Open the file, creating it (mode 600, folder 700) when `create` is set.
    async fn open(&self, create: bool) -> Result<Option<&SqlitePool>, String> {
        if let Some(p) = self.pool.get() {
            return Ok(Some(p));
        }
        if !create && !self.path.exists() {
            return Ok(None);
        }
        let pool = self
            .pool
            .get_or_try_init(|| async {
                prepare_file(&self.path)?;
                let o = SqliteConnectOptions::new()
                    .filename(&self.path)
                    .create_if_missing(true)
                    .foreign_keys(true);
                let pool = SqlitePoolOptions::new()
                    .max_connections(2)
                    .connect_with(o)
                    .await
                    .map_err(|e| format!("cannot open the history file: {e}"))?;
                sqlx::raw_sql(SCHEMA)
                    .execute(&pool)
                    .await
                    .map_err(|e| format!("cannot set up the history file: {e}"))?;
                Ok::<_, String>(pool)
            })
            .await?;
        Ok(Some(pool))
    }

    /// Store one snapshot and drop old ones.
    pub async fn record(
        &self,
        conn: &str,
        db: &str,
        at: i64,
        total: i64,
        tables: &[TableSize],
    ) -> Result<(), String> {
        let pool = self.open(true).await?.ok_or("no history file")?;
        let e = |e: sqlx::Error| format!("cannot write the history file: {e}");
        let mut tx = pool.begin().await.map_err(e)?;
        let id: i64 = sqlx::query(
            "INSERT INTO snapshot (conn, db, at, total) VALUES (?, ?, ?, ?) RETURNING id",
        )
        .bind(conn)
        .bind(db)
        .bind(at)
        .bind(total)
        .fetch_one(&mut *tx)
        .await
        .map_err(e)?
        .get(0);
        for t in tables {
            sqlx::query("INSERT OR REPLACE INTO snapshot_table (snapshot, schema, name, bytes, rows) VALUES (?, ?, ?, ?, ?)")
                .bind(id)
                .bind(&t.schema)
                .bind(&t.name)
                .bind(t.total())
                .bind(t.rows)
                .execute(&mut *tx)
                .await
                .map_err(e)?;
        }
        tx.commit().await.map_err(e)?;
        self.prune(conn, db, at).await
    }

    async fn prune(&self, conn: &str, db: &str, now: i64) -> Result<(), String> {
        let pool = self.open(false).await?.ok_or("no history file")?;
        let times: Vec<i64> =
            sqlx::query("SELECT at FROM snapshot WHERE conn = ? AND db = ? ORDER BY at")
                .bind(conn)
                .bind(db)
                .fetch_all(pool)
                .await
                .map_err(|e| e.to_string())?
                .iter()
                .map(|r| r.get(0))
                .collect();
        for at in storage::to_prune(&times, now) {
            sqlx::query("DELETE FROM snapshot WHERE conn = ? AND db = ? AND at = ?")
                .bind(conn)
                .bind(db)
                .bind(at)
                .execute(pool)
                .await
                .map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    /// Total size over time, oldest first.
    pub async fn series(&self, conn: &str, db: &str) -> Result<Vec<Point>, String> {
        let Some(pool) = self.open(false).await? else {
            return Ok(vec![]);
        };
        Ok(
            sqlx::query("SELECT at, total FROM snapshot WHERE conn = ? AND db = ? ORDER BY at")
                .bind(conn)
                .bind(db)
                .fetch_all(pool)
                .await
                .map_err(|e| e.to_string())?
                .iter()
                .map(|r| Point {
                    at: r.get(0),
                    total: r.get(1),
                })
                .collect(),
        )
    }

    /// Per-table sizes of the first and last snapshot.
    pub async fn ends(&self, conn: &str, db: &str) -> Result<Option<Ends>, String> {
        let Some(pool) = self.open(false).await? else {
            return Ok(None);
        };
        let ids = sqlx::query(
            "SELECT (SELECT id FROM snapshot WHERE conn = ?1 AND db = ?2 ORDER BY at LIMIT 1), \
                    (SELECT id FROM snapshot WHERE conn = ?1 AND db = ?2 ORDER BY at DESC LIMIT 1)",
        )
        .bind(conn)
        .bind(db)
        .fetch_one(pool)
        .await
        .map_err(|e| e.to_string())?;
        let (Some(first), Some(last)) =
            (ids.get::<Option<i64>, _>(0), ids.get::<Option<i64>, _>(1))
        else {
            return Ok(None);
        };
        let tables = |id: i64| async move {
            sqlx::query(AssertSqlSafe(
                "SELECT schema, name, bytes FROM snapshot_table WHERE snapshot = ?",
            ))
            .bind(id)
            .fetch_all(pool)
            .await
            .map_err(|e| e.to_string())
            .map(|rows| {
                rows.iter()
                    .map(|r| (r.get(0), r.get(1), r.get(2)))
                    .collect::<Vec<_>>()
            })
        };
        Ok(Some(Ends {
            first: tables(first).await?,
            last: tables(last).await?,
        }))
    }

    /// Databases of a connection that have history, so the sampler keeps them up.
    pub async fn databases(&self, conn: &str) -> Vec<String> {
        let Ok(Some(pool)) = self.open(false).await else {
            return vec![];
        };
        sqlx::query("SELECT DISTINCT db FROM snapshot WHERE conn = ? ORDER BY db")
            .bind(conn)
            .fetch_all(pool)
            .await
            .map(|rows| rows.iter().map(|r| r.get(0)).collect())
            .unwrap_or_default()
    }
}

pub struct Ends {
    pub first: Vec<(String, String, i64)>,
    pub last: Vec<(String, String, i64)>,
}

/// Make the folder (700) and an empty file (600) before SQLite opens it, so
/// table names and sizes are never readable by other users.
#[cfg(not(unix))]
fn prepare_file(path: &Path) -> Result<(), String> {
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir)
            .map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    }
    Ok(())
}

#[cfg(unix)]
fn prepare_file(path: &Path) -> Result<(), String> {
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty())
        && !dir.exists()
    {
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)
            .map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    }
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(path)
        .map_err(|e| format!("cannot create {}: {e}", path.display()))?;
    // An existing file keeps no wider rights than the owner's.
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
        .map_err(|e| format!("cannot set the mode of {}: {e}", path.display()))
}
