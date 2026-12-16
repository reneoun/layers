//! Database access: pools, catalog queries, row reads and writes, scripts.
//!
//! Every value is read back as text. Prepared queries cast each column to text
//! in SQL; scripts use the text protocol, where every value already is text.

use crate::config::{ConnConfig, Engine};
use crate::sql::{self, Filter, TypedCol, as_text, qualified};
use futures_util::StreamExt;
use sqlx::mysql::{MySqlConnectOptions, MySqlPool, MySqlSslMode};
use sqlx::pool::PoolOptions;
use sqlx::postgres::{PgConnectOptions, PgPool, PgSslMode};
use sqlx::{AssertSqlSafe, Column as _, Either, Row};
use std::time::Duration;

pub type Cell = Option<String>;
pub type Rows = Vec<Vec<Cell>>;

#[derive(Clone)]
pub enum Pool {
    Pg(PgPool),
    My(MySqlPool),
}

macro_rules! on_pool {
    ($pool:expr, $p:ident => $body:expr) => {
        match $pool {
            Pool::Pg($p) => $body,
            Pool::My($p) => $body,
        }
    };
}

/// Read every column of a row as text; binary data that is not UTF-8 becomes hex.
macro_rules! row_cells {
    ($row:expr) => {{
        let row = $row;
        (0..row.columns().len())
            .map(|i| match row.try_get_unchecked::<Option<String>, _>(i) {
                Ok(v) => v,
                Err(_) => match row.try_get_unchecked::<Option<Vec<u8>>, _>(i) {
                    Ok(v) => v.map(|b| hex(&b)),
                    Err(e) => Some(format!("<undecodable: {e}>")),
                },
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
        }
    }

    pub fn engine(&self) -> Engine {
        match self {
            Pool::Pg(_) => Engine::Postgres,
            Pool::My(_) => Engine::Mysql,
        }
    }

    /// Run a prepared query and return all rows as text.
    /// Every selected column must already be text (see [`sql::as_text`]).
    pub async fn rows(&self, sql: String, params: Vec<Cell>) -> Result<Rows, String> {
        on_pool!(self, p => {
            let mut q = sqlx::query(AssertSqlSafe(sql));
            for v in params {
                q = q.bind(v);
            }
            let rows = q.fetch_all(p).await.map_err(err)?;
            Ok(rows.iter().map(|r| row_cells!(r)).collect())
        })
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

    // ---- catalog --------------------------------------------------------

    /// Databases (PostgreSQL) or schemas (MySQL) on the server.
    pub async fn databases(&self) -> Result<Vec<String>, String> {
        let q = match self.engine() {
            Engine::Postgres => {
                "SELECT datname::text FROM pg_database WHERE datallowconn AND NOT datistemplate ORDER BY 1"
            }
            Engine::Mysql => {
                "SELECT CAST(SCHEMA_NAME AS CHAR) FROM information_schema.SCHEMATA ORDER BY 1"
            }
        };
        Ok(first_col(self.rows(q.to_string(), vec![]).await?))
    }

    /// Schemas inside the connected PostgreSQL database, `public` first.
    pub async fn schemas(&self) -> Result<Vec<String>, String> {
        let q = "SELECT nspname::text FROM pg_namespace \
                 WHERE nspname !~ '^pg_' AND nspname <> 'information_schema' \
                 ORDER BY nspname <> 'public', 1";
        Ok(first_col(self.rows(q.to_string(), vec![]).await?))
    }

    pub async fn tables(&self, schema: &str) -> Result<Vec<TableEntry>, String> {
        let e = self.engine();
        let q = match e {
            Engine::Postgres => {
                "SELECT c.relname::text, \
                   CASE c.relkind WHEN 'r' THEN 'table' WHEN 'p' THEN 'table' WHEN 'v' THEN 'view' \
                     WHEN 'm' THEN 'materialized view' WHEN 'f' THEN 'foreign table' END, \
                   CASE WHEN c.reltuples < 0 THEN NULL ELSE c.reltuples::bigint END::text \
                 FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
                 WHERE n.nspname = $1 AND c.relkind IN ('r','p','v','m','f') AND NOT c.relispartition \
                 ORDER BY 1"
            }
            Engine::Mysql => {
                "SELECT CAST(TABLE_NAME AS CHAR), \
                   CAST(CASE TABLE_TYPE WHEN 'VIEW' THEN 'view' ELSE 'table' END AS CHAR), \
                   CAST(TABLE_ROWS AS CHAR) \
                 FROM information_schema.TABLES WHERE TABLE_SCHEMA = ? ORDER BY 1"
            }
        };
        let rows = self
            .rows(q.to_string(), vec![Some(schema.to_string())])
            .await?;
        let mut out = Vec::new();
        for r in rows {
            let name = r[0].clone().unwrap_or_default();
            let kind = r[1].clone().unwrap_or_default();
            let estimate = r[2].as_deref().and_then(|s| s.parse::<i64>().ok());
            out.push(TableEntry {
                name,
                kind,
                rows: estimate,
                exact: false,
            });
        }
        // Estimates are poor for small or freshly loaded tables: count those exactly.
        for t in out.iter_mut().take(300) {
            if t.kind == "table" && t.rows.unwrap_or(0) < 20_000 {
                let q = format!(
                    "SELECT {} FROM {}",
                    as_text(e, "COUNT(*)"),
                    qualified(e, schema, &t.name)
                );
                if let Ok(r) = self.rows(q, vec![]).await
                    && let Some(n) = r
                        .first()
                        .and_then(|r| r[0].as_deref())
                        .and_then(|s| s.parse().ok())
                {
                    t.rows = Some(n);
                    t.exact = true;
                }
            }
        }
        Ok(out)
    }

    pub async fn table_info(&self, schema: &str, table: &str) -> Result<TableInfo, String> {
        let s = Some(schema.to_string());
        let t = Some(table.to_string());
        let st = vec![s.clone(), t.clone()];
        let mut info = TableInfo::default();
        match self.engine() {
            Engine::Postgres => {
                let cols = self
                    .rows(
                        "SELECT a.attname::text, format_type(a.atttypid, a.atttypmod), \
                           (NOT a.attnotnull)::text, pg_get_expr(d.adbin, d.adrelid), \
                           CASE WHEN a.attidentity <> '' THEN 'identity' \
                                WHEN a.attgenerated <> '' THEN 'generated' ELSE '' END \
                         FROM pg_attribute a \
                         JOIN pg_class c ON c.oid = a.attrelid \
                         JOIN pg_namespace n ON n.oid = c.relnamespace \
                         LEFT JOIN pg_attrdef d ON d.adrelid = a.attrelid AND d.adnum = a.attnum \
                         WHERE n.nspname = $1 AND c.relname = $2 AND a.attnum > 0 AND NOT a.attisdropped \
                         ORDER BY a.attnum"
                            .into(),
                        st.clone(),
                    )
                    .await?;
                info.columns = cols
                    .into_iter()
                    .map(|r| Column {
                        name: r[0].clone().unwrap_or_default(),
                        cast: r[1].clone().unwrap_or_default(),
                        data_type: r[1].clone().unwrap_or_default(),
                        nullable: r[2].as_deref() == Some("true"),
                        default: r[3].clone(),
                        extra: r[4].clone().unwrap_or_default(),
                    })
                    .collect();
                if info.columns.is_empty() {
                    return Ok(info);
                }
                let rel = "(SELECT c.oid FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
                           WHERE n.nspname = $1 AND c.relname = $2)";
                info.primary_key = first_col(
                    self.rows(
                        format!(
                            "SELECT a.attname::text FROM pg_index i \
                             JOIN pg_attribute a ON a.attrelid = i.indrelid AND a.attnum = ANY(i.indkey) \
                             WHERE i.indrelid = {rel} AND i.indisprimary \
                             ORDER BY array_position(i.indkey::int2[], a.attnum)"
                        ),
                        st.clone(),
                    )
                    .await?,
                );
                info.indexes = self
                    .rows(
                        format!(
                            "SELECT ic.relname::text, pg_get_indexdef(i.indexrelid), \
                               i.indisunique::text, i.indisprimary::text \
                             FROM pg_index i JOIN pg_class ic ON ic.oid = i.indexrelid \
                             WHERE i.indrelid = {rel} ORDER BY i.indisprimary DESC, 1"
                        ),
                        st.clone(),
                    )
                    .await?
                    .into_iter()
                    .map(|r| Index {
                        name: r[0].clone().unwrap_or_default(),
                        definition: r[1].clone().unwrap_or_default(),
                        unique: r[2].as_deref() == Some("true"),
                        primary: r[3].as_deref() == Some("true"),
                    })
                    .collect();
                info.foreign_keys = self
                    .rows(
                        format!(
                            "SELECT conname::text, pg_get_constraintdef(oid) FROM pg_constraint \
                             WHERE conrelid = {rel} AND contype = 'f' ORDER BY 1"
                        ),
                        st,
                    )
                    .await?
                    .into_iter()
                    .map(|r| ForeignKey {
                        name: r[0].clone().unwrap_or_default(),
                        definition: r[1].clone().unwrap_or_default(),
                    })
                    .collect();
            }
            Engine::Mysql => {
                let cols = self
                    .rows(
                        "SELECT CAST(COLUMN_NAME AS CHAR), CAST(COLUMN_TYPE AS CHAR), \
                           CAST(IS_NULLABLE AS CHAR), CAST(COLUMN_DEFAULT AS CHAR), CAST(EXTRA AS CHAR) \
                         FROM information_schema.COLUMNS WHERE TABLE_SCHEMA = ? AND TABLE_NAME = ? \
                         ORDER BY ORDINAL_POSITION"
                            .into(),
                        st.clone(),
                    )
                    .await?;
                info.columns = cols
                    .into_iter()
                    .map(|r| Column {
                        name: r[0].clone().unwrap_or_default(),
                        cast: String::new(),
                        data_type: r[1].clone().unwrap_or_default(),
                        nullable: r[2].as_deref() == Some("YES"),
                        default: r[3].clone(),
                        extra: r[4].clone().unwrap_or_default(),
                    })
                    .collect();
                if info.columns.is_empty() {
                    return Ok(info);
                }
                info.primary_key = first_col(
                    self.rows(
                        "SELECT CAST(COLUMN_NAME AS CHAR) FROM information_schema.KEY_COLUMN_USAGE \
                         WHERE TABLE_SCHEMA = ? AND TABLE_NAME = ? AND CONSTRAINT_NAME = 'PRIMARY' \
                         ORDER BY ORDINAL_POSITION"
                            .into(),
                        st.clone(),
                    )
                    .await?,
                );
                info.indexes = self
                    .rows(
                        "SELECT CAST(INDEX_NAME AS CHAR), \
                           CAST(GROUP_CONCAT(COLUMN_NAME ORDER BY SEQ_IN_INDEX SEPARATOR ', ') AS CHAR), \
                           CAST(MIN(NON_UNIQUE) AS CHAR) \
                         FROM information_schema.STATISTICS WHERE TABLE_SCHEMA = ? AND TABLE_NAME = ? \
                         GROUP BY INDEX_NAME ORDER BY INDEX_NAME <> 'PRIMARY', 1"
                            .into(),
                        st.clone(),
                    )
                    .await?
                    .into_iter()
                    .map(|r| {
                        let name = r[0].clone().unwrap_or_default();
                        let unique = r[2].as_deref() == Some("0");
                        Index {
                            primary: name == "PRIMARY",
                            definition: format!(
                                "{}({})",
                                if unique { "UNIQUE " } else { "" },
                                r[1].clone().unwrap_or_default()
                            ),
                            name,
                            unique,
                        }
                    })
                    .collect();
                info.foreign_keys = self
                    .rows(
                        "SELECT CAST(CONSTRAINT_NAME AS CHAR), \
                           CAST(CONCAT('FOREIGN KEY (', GROUP_CONCAT(COLUMN_NAME ORDER BY ORDINAL_POSITION SEPARATOR ', '), \
                             ') REFERENCES ', REFERENCED_TABLE_SCHEMA, '.', REFERENCED_TABLE_NAME, '(', \
                             GROUP_CONCAT(REFERENCED_COLUMN_NAME ORDER BY ORDINAL_POSITION SEPARATOR ', '), ')') AS CHAR) \
                         FROM information_schema.KEY_COLUMN_USAGE \
                         WHERE TABLE_SCHEMA = ? AND TABLE_NAME = ? AND REFERENCED_TABLE_NAME IS NOT NULL \
                         GROUP BY CONSTRAINT_NAME, REFERENCED_TABLE_SCHEMA, REFERENCED_TABLE_NAME ORDER BY 1"
                            .into(),
                        st,
                    )
                    .await?
                    .into_iter()
                    .map(|r| ForeignKey {
                        name: r[0].clone().unwrap_or_default(),
                        definition: r[1].clone().unwrap_or_default(),
                    })
                    .collect();
            }
        }
        Ok(info)
    }

    // ---- row grid -------------------------------------------------------

    pub async fn page(&self, q: &GridQuery<'_>) -> Result<(u64, Rows), String> {
        let e = self.engine();
        let params = |binds: usize| -> Vec<Cell> {
            match &q.filter_value {
                Some(v) if binds > 0 => vec![Some(format!("%{}%", sql::escape_like(v))); binds],
                _ => vec![],
            }
        };
        let (count_sql, binds) = sql::count(e, q.schema, q.table, q.columns, &q.filter);
        let total = self
            .rows(count_sql, params(binds))
            .await?
            .first()
            .and_then(|r| r[0].as_deref())
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        let (select_sql, binds) = sql::select(&q.select(Some(q.limit), q.offset));
        let rows = self.rows(select_sql, params(binds)).await?;
        Ok((total, rows))
    }

    // ---- scripts --------------------------------------------------------

    /// Run SQL text (one or more statements) on a fresh connection that is
    /// closed afterwards, so no session state or open transaction leaks into
    /// the pool. `use_db` selects the database first (MySQL).
    pub async fn script(
        &self,
        use_db: Option<&str>,
        script: String,
        read_only: bool,
        max_rows: usize,
    ) -> ScriptOutcome {
        let mut out = ScriptOutcome::default();
        let e = self.engine();
        let prelude = prelude(e, use_db, read_only);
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
                if read_only {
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

    /// Stream a script's rows as CSV chunks into `tx`. Read-only, fresh connection.
    pub async fn script_csv(
        &self,
        use_db: Option<String>,
        script: String,
        tx: tokio::sync::mpsc::Sender<Result<Vec<u8>, std::io::Error>>,
    ) {
        let e = self.engine();
        let prelude = prelude(e, use_db.as_deref(), true);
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
                let _ = tx.send(Ok(csv.finish())).await;
                Ok(())
            }
            .await
        });
        if let Err(e) = res {
            let _ = tx.send(Err(std::io::Error::other(e))).await;
        }
    }

    /// Stream a table's rows (with the grid's filter and sort) as CSV chunks.
    pub async fn table_csv(
        &self,
        sql: String,
        params: Vec<Cell>,
        header: Vec<String>,
        tx: tokio::sync::mpsc::Sender<Result<Vec<u8>, std::io::Error>>,
    ) {
        let res: Result<(), String> = on_pool!(self, p => {
            async {
                let mut csv = CsvChunks::default();
                csv.row(&header.into_iter().map(Some).collect::<Vec<_>>());
                let mut q = sqlx::query(AssertSqlSafe(sql));
                for v in params {
                    q = q.bind(v);
                }
                let mut stream = q.fetch(p);
                while let Some(row) = stream.next().await {
                    let row = row.map_err(err)?;
                    csv.row(&row_cells!(&row));
                    if let Some(chunk) = csv.take_if_full()
                        && tx.send(Ok(chunk)).await.is_err() {
                            return Ok(());
                        }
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
        .acquire_timeout(Duration::from_secs(10))
        .idle_timeout(Duration::from_secs(300))
}

fn prelude(e: Engine, use_db: Option<&str>, read_only: bool) -> Vec<String> {
    let mut v = Vec::new();
    if let (Engine::Mysql, Some(db)) = (e, use_db) {
        v.push(format!("USE {}", sql::quote_ident(e, db)));
    }
    if read_only {
        v.push("START TRANSACTION READ ONLY".to_string());
    }
    v
}

fn first_col(rows: Rows) -> Vec<String> {
    rows.into_iter()
        .filter_map(|r| r.into_iter().next().flatten())
        .collect()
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

#[derive(Clone, Debug)]
pub struct TableEntry {
    pub name: String,
    pub kind: String,
    pub rows: Option<i64>,
    pub exact: bool,
}

#[derive(Clone, Debug, Default)]
pub struct Column {
    pub name: String,
    pub data_type: String,
    /// PostgreSQL: the type text parameters are cast to. Empty for MySQL.
    pub cast: String,
    pub nullable: bool,
    pub default: Option<String>,
    pub extra: String,
}

#[derive(Clone, Debug)]
pub struct Index {
    pub name: String,
    pub definition: String,
    pub unique: bool,
    pub primary: bool,
}

#[derive(Clone, Debug)]
pub struct ForeignKey {
    pub name: String,
    pub definition: String,
}

#[derive(Clone, Debug, Default)]
pub struct TableInfo {
    pub columns: Vec<Column>,
    pub primary_key: Vec<String>,
    pub indexes: Vec<Index>,
    pub foreign_keys: Vec<ForeignKey>,
}

impl TableInfo {
    pub fn column_names(&self) -> Vec<String> {
        self.columns.iter().map(|c| c.name.clone()).collect()
    }
    pub fn column(&self, name: &str) -> Option<&Column> {
        self.columns.iter().find(|c| c.name == name)
    }
    pub fn typed(&self, name: &str) -> TypedCol {
        TypedCol {
            name: name.to_string(),
            cast: self
                .column(name)
                .map(|c| c.cast.clone())
                .unwrap_or_default(),
        }
    }
    pub fn typed_pk(&self) -> Vec<TypedCol> {
        self.primary_key.iter().map(|n| self.typed(n)).collect()
    }
}

/// What the row grid asks for.
pub struct GridQuery<'a> {
    pub engine: Engine,
    pub schema: &'a str,
    pub table: &'a str,
    pub columns: &'a [String],
    pub filter: Option<Filter>,
    pub filter_value: Option<String>,
    pub sort: Option<(&'a str, bool)>,
    pub limit: u64,
    pub offset: u64,
}

impl<'a> GridQuery<'a> {
    pub fn select(&self, limit: Option<u64>, offset: u64) -> sql::Select<'a> {
        sql::Select {
            engine: self.engine,
            schema: self.schema,
            table: self.table,
            columns: self.columns,
            filter: self.filter.clone(),
            sort: self.sort,
            limit,
            offset,
        }
    }

    pub fn filter_params(&self, binds: usize) -> Vec<Cell> {
        match &self.filter_value {
            Some(v) if binds > 0 => vec![Some(format!("%{}%", sql::escape_like(v))); binds],
            _ => vec![],
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct ResultSet {
    pub columns: Vec<String>,
    pub rows: Rows,
    pub total_rows: usize,
    pub affected: Option<u64>,
}

#[derive(Clone, Debug, Default)]
pub struct ScriptOutcome {
    pub sets: Vec<ResultSet>,
    pub error: Option<String>,
}
