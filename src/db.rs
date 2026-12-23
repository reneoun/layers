//! Database access: pools, catalog queries, row reads and writes, scripts.
//!
//! Every value is read back as text. Prepared queries cast each column to text
//! in SQL; scripts use the text protocol, where every value already is text.

use crate::config::{ConnConfig, Engine};
use crate::sql;
use futures_util::StreamExt;

use sqlx::mysql::{MySqlColumn, MySqlConnectOptions, MySqlPool, MySqlSslMode};
use sqlx::pool::PoolOptions;
use sqlx::postgres::{PgColumn, PgConnectOptions, PgPool, PgSslMode};
use sqlx::sqlite::{SqliteColumn, SqliteConnectOptions, SqlitePool};
use sqlx::{AssertSqlSafe, Column as _, ColumnOrigin, Either, Row, TypeInfo as _, ValueRef as _};
use std::time::Duration;

pub type Cell = Option<String>;
pub type Rows = Vec<Vec<Cell>>;

#[derive(Clone)]
pub enum Pool {
    Pg(PgPool),
    My(MySqlPool),
    /// The flag says the file was opened read-only.
    Lite(SqlitePool, bool),
}

macro_rules! on_pool {
    ($pool:expr, $p:ident => $body:expr) => {
        match $pool {
            Pool::Pg($p) => $body,
            Pool::My($p) => $body,
            Pool::Lite($p, _) => $body,
        }
    };
}

/// SQLite keeps the type with each value, so it can say a value is a BLOB
/// even when the column is declared otherwise.
trait IsBlob {
    fn is_blob(&self, _column: usize) -> bool {
        false
    }
}
impl IsBlob for sqlx::postgres::PgRow {}
impl IsBlob for sqlx::mysql::MySqlRow {}
impl IsBlob for sqlx::sqlite::SqliteRow {
    fn is_blob(&self, column: usize) -> bool {
        self.try_get_raw(column)
            .is_ok_and(|v| v.type_info().name() == "BLOB")
    }
}

/// Read every column of a row as text; binary data that is not UTF-8 becomes hex.
macro_rules! row_cells {
    ($row:expr) => {{
        let row = $row;
        (0..row.columns().len())
            .map(|i| {
                let text = if row.is_blob(i) {
                    Err(())
                } else {
                    row.try_get_unchecked::<Option<String>, _>(i)
                        .map_err(|_| ())
                };
                match text {
                    Ok(v) => v,
                    Err(()) => match row.try_get_unchecked::<Option<Vec<u8>>, _>(i) {
                        Ok(v) => v.map(|b| hex(&b)),
                        Err(e) => Some(format!("<undecodable: {e}>")),
                    },
                }
            })
            .collect::<Vec<Cell>>()
    }};
}

fn hex(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(2 + bytes.len() * 2);
    s.push_str("0x");
    for b in bytes {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

fn err(e: sqlx::Error) -> String {
    match e {
        sqlx::Error::Database(d) => d.message().to_string(),
        other => other.to_string(),
    }
}

impl Pool {
    /// Build a lazy pool: nothing connects until the first query.
    pub fn new(cfg: &ConnConfig, database: Option<&str>) -> Pool {
        match cfg.engine {
            Engine::Postgres => {
                let mut o = PgConnectOptions::new_without_pgpass()
                    .host(&cfg.host)
                    .port(cfg.port())
                    .username(&cfg.user)
                    .password(&cfg.password)
                    .ssl_mode(PgSslMode::Prefer)
                    .application_name("layers");
                if let Some(db) = database {
                    o = o.database(db);
                }
                Pool::Pg(pool_options().connect_lazy_with(o))
            }
            Engine::Mysql => {
                let mut o = MySqlConnectOptions::new()
                    .host(&cfg.host)
                    .port(cfg.port())
                    .username(&cfg.user)
                    .password(&cfg.password)
                    .ssl_mode(MySqlSslMode::Preferred);
                if let Some(db) = database {
                    o = o.database(db);
                }
                Pool::My(pool_options().connect_lazy_with(o))
            }
            Engine::Sqlite => {
                // config::parse has checked that a path is set.
                let o = SqliteConnectOptions::new()
                    .filename(cfg.path.clone().unwrap_or_default())
                    .read_only(cfg.read_only)
                    .create_if_missing(cfg.create)
                    .foreign_keys(true);
                Pool::Lite(pool_options().connect_lazy_with(o), cfg.read_only)
            }
        }
    }

    /// The error for a write on a connection opened read-only.
    fn refuse_write(&self) -> Result<(), String> {
        match self {
            Pool::Lite(_, true) => Err(
                "this connection is read-only (read_only = true in the config file); nothing was changed"
                    .into(),
            ),
            _ => Ok(()),
        }
    }

    pub fn engine(&self) -> Engine {
        match self {
            Pool::Pg(_) => Engine::Postgres,
            Pool::My(_) => Engine::Mysql,
            Pool::Lite(..) => Engine::Sqlite,
        }
    }

    /// Run a prepared query and return all rows as text.
    /// Every selected column must already be text (see [`sql::as_text`]).
    pub async fn rows(&self, sql: impl Into<String>, params: Vec<Cell>) -> Result<Rows, String> {
        on_pool!(self, p => {
            let mut q = sqlx::query(AssertSqlSafe(sql.into()));
            for v in params {
                q = q.bind(v);
            }
            let rows = q.fetch_all(p).await.map_err(err)?;
            Ok(rows.iter().map(|r| row_cells!(r)).collect())
        })
    }

    /// Run a catalog query in a read-only transaction that the server stops
    /// after [`crate::storage::QUERY_TIMEOUT_MS`]. Every column must be text.
    pub async fn catalog(&self, sql: &str, params: Vec<Cell>) -> Result<Rows, String> {
        let ms = crate::storage::QUERY_TIMEOUT_MS;
        macro_rules! fetch {
            ($tx:expr) => {{
                let mut q = sqlx::query(AssertSqlSafe(sql.to_string()));
                for v in params {
                    q = q.bind(v);
                }
                q.fetch_all(&mut *$tx).await.map_err(err)
            }};
        }
        match self {
            Pool::Pg(p) => {
                let mut tx = p.begin_with("BEGIN READ ONLY").await.map_err(err)?;
                sqlx::query(AssertSqlSafe(format!("SET LOCAL statement_timeout = {ms}")))
                    .execute(&mut *tx)
                    .await
                    .map_err(err)?;
                let rows = fetch!(tx);
                let _ = tx.rollback().await;
                Ok(rows?.iter().map(|r| row_cells!(r)).collect())
            }
            Pool::My(p) => {
                let mut c = p.acquire().await.map_err(err)?;
                // Fresh table statistics instead of a cache up to a day old, and a
                // time limit for SELECTs. Servers without these variables (MariaDB)
                // ignore the failure. Both are put back before the connection is reused.
                let _ = sqlx::raw_sql("SET SESSION information_schema_stats_expiry = 0")
                    .execute(&mut *c)
                    .await;
                let _ = sqlx::raw_sql(AssertSqlSafe(format!(
                    "SET SESSION max_execution_time = {ms}"
                )))
                .execute(&mut *c)
                .await;
                let rows = async {
                    sqlx::raw_sql("START TRANSACTION READ ONLY")
                        .execute(&mut *c)
                        .await
                        .map_err(err)?;
                    let rows = fetch!(c);
                    let _ = sqlx::raw_sql("ROLLBACK").execute(&mut *c).await;
                    rows
                }
                .await;
                let _ = sqlx::raw_sql(
                    "SET SESSION information_schema_stats_expiry = DEFAULT, max_execution_time = DEFAULT",
                )
                .execute(&mut *c)
                .await;
                Ok(rows?.iter().map(|r| row_cells!(r)).collect())
            }
            Pool::Lite(..) => self.rows(sql, params).await,
        }
    }

    /// Run one write in a transaction. Commits only when the number of affected
    /// rows is within `min..=max`; otherwise rolls back and reports an error.
    pub async fn write(
        &self,
        sql: String,
        params: Vec<Cell>,
        min: u64,
        max: u64,
    ) -> Result<u64, String> {
        self.refuse_write()?;
        on_pool!(self, p => {
            let mut tx = p.begin().await.map_err(err)?;
            let mut q = sqlx::query(AssertSqlSafe(sql));
            for v in params {
                q = q.bind(v);
            }
            let n = q.execute(&mut *tx).await.map_err(err)?.rows_affected();
            if n < min || n > max {
                let _ = tx.rollback().await;
                return Err(format!(
                    "the statement would affect {n} rows (expected {}); nothing was changed",
                    if min == max { min.to_string() } else { format!("{min} to {max}") }
                ));
            }
            tx.commit().await.map_err(err)?;
            Ok(n)
        })
    }

    /// Run the same write once per key in one transaction. Every run must
    /// affect exactly one row; otherwise everything is rolled back.
    pub async fn write_each(&self, sql: &str, keys: Vec<Vec<Cell>>) -> Result<u64, String> {
        self.refuse_write()?;
        on_pool!(self, p => {
            let mut tx = p.begin().await.map_err(err)?;
            let mut done = 0;
            for key in keys {
                let label = key.iter().flatten().cloned().collect::<Vec<_>>().join(", ");
                let mut q = sqlx::query(AssertSqlSafe(sql.to_string()));
                for v in key {
                    q = q.bind(v);
                }
                let res = q.execute(&mut *tx).await.map_err(err);
                match res.map(|r| r.rows_affected()) {
                    Ok(1) => done += 1,
                    other => {
                        let _ = tx.rollback().await;
                        let why = match other {
                            Ok(n) => format!("it matches {n} rows, not 1"),
                            Err(e) => e,
                        };
                        return Err(format!("Row {label}: {why}. Nothing was changed."));
                    }
                }
            }
            tx.commit().await.map_err(err)?;
            Ok(done)
        })
    }

    // ---- scripts --------------------------------------------------------

    /// Run SQL text (one or more statements) on a fresh connection that is
    /// closed afterwards, so no session state or open transaction leaks into
    /// the pool.
    pub async fn script(&self, scope: &Scope, script: String, max_rows: usize) -> ScriptOutcome {
        let mut out = ScriptOutcome::default();
        let prelude = scope.prelude(self.engine());
        let res: Result<(), String> = on_pool!(self, p => {
            async {
                let mut conn = p.acquire().await.map_err(err)?;
                conn.close_on_drop();
                for stmt in prelude {
                    sqlx::raw_sql(AssertSqlSafe(stmt)).execute(&mut *conn).await.map_err(err)?;
                }
                let mut cur = ResultSet::default();
                let mut failure = None;
                {
                    let mut stream = sqlx::raw_sql(AssertSqlSafe(script)).fetch_many(&mut *conn);
                    while let Some(item) = stream.next().await {
                        match item {
                            Ok(Either::Right(row)) => {
                                if cur.columns.is_empty() {
                                    cur.columns =
                                        row.columns().iter().map(|c| c.name().to_string()).collect();
                                    cur.sources = row.columns().iter().map(|c| c.source()).collect();
                                }
                                cur.total_rows += 1;
                                if cur.rows.len() < max_rows {
                                    cur.rows.push(row_cells!(&row));
                                }
                            }
                            Ok(Either::Left(done)) => {
                                cur.affected = Some(done.rows_affected());
                                out.sets.push(std::mem::take(&mut cur));
                            }
                            Err(e) => {
                                failure = Some(err(e));
                                break;
                            }
                        }
                    }
                }
                if !cur.columns.is_empty() {
                    out.sets.push(cur);
                }
                if scope.read_only {
                    let _ = sqlx::raw_sql("ROLLBACK").execute(&mut *conn).await;
                }
                match failure {
                    Some(f) => Err(f),
                    None => Ok(()),
                }
            }
            .await
        });
        if let Err(e) = res {
            out.error = Some(e);
        }
        out
    }

    /// Stream a script's rows as CSV chunks into `tx`, on a fresh connection.
    /// `header` is written when there are no rows to take the names from.
    pub async fn script_csv(
        &self,
        scope: Scope,
        script: String,
        header: Vec<String>,
        tx: tokio::sync::mpsc::Sender<Result<Vec<u8>, std::io::Error>>,
    ) {
        let prelude = scope.prelude(self.engine());
        let res: Result<(), String> = on_pool!(self, p => {
            async {
                let mut conn = p.acquire().await.map_err(err)?;
                conn.close_on_drop();
                for stmt in prelude {
                    sqlx::raw_sql(AssertSqlSafe(stmt)).execute(&mut *conn).await.map_err(err)?;
                }
                let mut csv = CsvChunks::default();
                let mut stream = sqlx::raw_sql(AssertSqlSafe(script)).fetch_many(&mut *conn);
                let mut need_header = true;
                let mut wrote_any = false;
                while let Some(item) = stream.next().await {
                    match item.map_err(err)? {
                        Either::Right(row) => {
                            if need_header {
                                // A blank line separates result sets.
                                if wrote_any {
                                    csv.blank();
                                }
                                wrote_any = true;
                                let names: Vec<Cell> =
                                    row.columns().iter().map(|c| Some(c.name().to_string())).collect();
                                csv.row(&names);
                                need_header = false;
                            }
                            csv.row(&row_cells!(&row));
                        }
                        Either::Left(_) => need_header = true,
                    }
                    if let Some(chunk) = csv.take_if_full()
                        && tx.send(Ok(chunk)).await.is_err() {
                            return Ok(());
                        }
                }
                if !wrote_any && !header.is_empty() {
                    csv.row(&header.into_iter().map(Some).collect::<Vec<_>>());
                }
                let _ = tx.send(Ok(csv.finish())).await;
                Ok(())
            }
            .await
        });
        if let Err(e) = res {
            let _ = tx.send(Err(std::io::Error::other(e))).await;
        }
    }
}

fn pool_options<DB: sqlx::Database>() -> PoolOptions<DB> {
    PoolOptions::new()
        .max_connections(5)
        .min_connections(0)
        .acquire_timeout(Duration::from_secs(5))
        .idle_timeout(Duration::from_secs(300))
}

/// Builds CSV text and hands it out in chunks.
#[derive(Default)]
struct CsvChunks {
    buf: Vec<u8>,
}

impl CsvChunks {
    fn row(&mut self, cells: &[Cell]) {
        let mut w = csv::WriterBuilder::new().from_writer(Vec::new());
        // NULL becomes an empty field.
        let _ = w.write_record(cells.iter().map(|c| c.as_deref().unwrap_or("")));
        if let Ok(bytes) = w.into_inner() {
            self.buf.extend_from_slice(&bytes);
        }
    }
    fn blank(&mut self) {
        self.buf.extend_from_slice(b"\n");
    }
    fn take_if_full(&mut self) -> Option<Vec<u8>> {
        (self.buf.len() >= 64 * 1024).then(|| std::mem::take(&mut self.buf))
    }
    fn finish(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.buf)
    }
}

/// Where a result column comes from, as reported by the server.
#[derive(Clone, Debug, PartialEq)]
pub enum Source {
    /// Table OID and column number.
    Pg { table: u32, column: i16 },
    /// `schema.table` and the column's own name.
    My { table: String, column: String },
    /// Table name and the column's own name.
    Lite { table: String, column: String },
}

impl Source {
    pub fn same_table(&self, other: &Source) -> bool {
        match (self, other) {
            (Source::Pg { table: a, .. }, Source::Pg { table: b, .. }) => a == b,
            (Source::My { table: a, .. }, Source::My { table: b, .. }) => a == b,
            (Source::Lite { table: a, .. }, Source::Lite { table: b, .. }) => a == b,
            _ => false,
        }
    }
}

trait HasSource {
    fn source(&self) -> Option<Source>;
}

impl HasSource for PgColumn {
    fn source(&self) -> Option<Source> {
        Some(Source::Pg {
            table: self.relation_id()?.0,
            column: self.relation_attribute_no()?,
        })
    }
}

impl HasSource for MySqlColumn {
    fn source(&self) -> Option<Source> {
        match self.origin() {
            ColumnOrigin::Table(t) => Some(Source::My {
                table: t.table.to_string(),
                column: t.name.to_string(),
            }),
            _ => None,
        }
    }
}

impl HasSource for SqliteColumn {
    fn source(&self) -> Option<Source> {
        match self.origin() {
            ColumnOrigin::Table(t) => Some(Source::Lite {
                table: t.table.to_string(),
                column: t.name.to_string(),
            }),
            _ => None,
        }
    }
}

/// How to run a script.
#[derive(Clone, Debug, Default)]
pub struct Scope {
    /// MySQL: the database to `USE`.
    pub db: Option<String>,
    /// PostgreSQL: the schema that unqualified names resolve to first.
    pub schema: Option<String>,
    pub read_only: bool,
}

impl Scope {
    fn prelude(&self, e: Engine) -> Vec<String> {
        let mut v = Vec::new();
        match (e, &self.db, &self.schema) {
            (Engine::Mysql, Some(db), _) => v.push(format!("USE {}", sql::quote_ident(e, db))),
            (Engine::Postgres, _, Some(s)) if s != "public" => v.push(format!(
                "SET search_path TO {}, public",
                sql::quote_ident(e, s)
            )),
            _ => {}
        }
        if self.read_only {
            v.push(
                match e {
                    // SQLite has no read-only transactions; this refuses writes
                    // on the connection, which is closed after the script.
                    Engine::Sqlite => "PRAGMA query_only = ON",
                    _ => "START TRANSACTION READ ONLY",
                }
                .to_string(),
            );
        }
        v
    }
}

#[derive(Clone, Debug, Default)]
pub struct ResultSet {
    pub columns: Vec<String>,
    pub sources: Vec<Option<Source>>,
    pub rows: Rows,
    pub total_rows: usize,
    pub affected: Option<u64>,
}

#[derive(Clone, Debug, Default)]
pub struct ScriptOutcome {
    pub sets: Vec<ResultSet>,
    pub error: Option<String>,
}
