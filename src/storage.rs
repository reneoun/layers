//! How much room a database takes, where it goes, how it grows, and what is
//! known about the machines involved. Read-only catalog queries only.

use crate::config::{ConnConfig, Engine};
use crate::db::{Pool, Rows};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// How long one catalog query may take before the server stops it.
pub const QUERY_TIMEOUT_MS: u64 = 5_000;
/// SQLite page statistics read every page of the file; larger files are skipped.
pub const SQLITE_SCAN_LIMIT: i64 = 1 << 30;
/// SQLite has no row estimates without ANALYZE; small files are counted.
pub const SQLITE_COUNT_LIMIT: i64 = 64 << 20;
/// How many tables the "largest tables" chart shows.
pub const TOP_TABLES: usize = 15;

/// One panel's data, or why it is missing. A missing panel never fails the page.
#[derive(Clone, Debug)]
pub enum Panel<T> {
    Ready(T),
    /// The database user may not read it.
    Denied,
    /// Not reported by this engine or setup; the text says why.
    Missing(String),
}

impl<T> Panel<T> {
    pub fn from_result(r: Result<T, String>) -> Panel<T> {
        match r {
            Ok(v) => Panel::Ready(v),
            Err(e) if is_permission_error(&e) => Panel::Denied,
            Err(e) => Panel::Missing(e),
        }
    }
    pub fn ready(&self) -> Option<&T> {
        match self {
            Panel::Ready(v) => Some(v),
            _ => None,
        }
    }
}

/// Whether a database error means "you may not read this".
pub fn is_permission_error(e: &str) -> bool {
    let e = e.to_ascii_lowercase();
    [
        "permission denied",
        "access denied",
        "must be superuser",
        "privilege",
        "not authorized",
        "insufficient",
        "denied for user",
    ]
    .iter()
    .any(|p| e.contains(p))
}

/// The size of one table, split the way the engine reports it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TableSize {
    pub schema: String,
    pub name: String,
    pub data: i64,
    pub index: i64,
    /// PostgreSQL out-of-line storage for large values.
    pub toast: i64,
    pub rows: Option<i64>,
    /// Counted rather than estimated.
    pub rows_exact: bool,
    /// Bytes the engine could hand back (dead rows, free pages), when known.
    pub reclaimable: Option<i64>,
}

impl TableSize {
    pub fn total(&self) -> i64 {
        self.data + self.index + self.toast
    }
}

/// Everything the "volume now" panels need.
#[derive(Clone, Debug, Default)]
pub struct Volume {
    /// The whole database (PostgreSQL), schema (MySQL) or file (SQLite).
    pub total: i64,
    pub data: i64,
    pub index: i64,
    /// PostgreSQL only.
    pub toast: Option<i64>,
    /// What the total holds beyond the user tables: catalogs, free pages.
    pub other: i64,
    pub tables: Vec<TableSize>,
    /// Size per schema (PostgreSQL) inside this database.
    pub groups: Vec<(String, i64)>,
    pub groups_label: &'static str,
}

impl Volume {
    /// Build totals from the table list. `total` is the engine's own figure
    /// when it has one; otherwise the sum of the tables.
    pub fn from_tables(mut tables: Vec<TableSize>, total: Option<i64>, toast: bool) -> Volume {
        tables.sort_by(|a, b| b.total().cmp(&a.total()).then(a.name.cmp(&b.name)));
        let data: i64 = tables.iter().map(|t| t.data).sum();
        let index: i64 = tables.iter().map(|t| t.index).sum();
        let toast_sum: i64 = tables.iter().map(|t| t.toast).sum();
        let sum = data + index + toast_sum;
        let total = total.unwrap_or(sum).max(sum);
        let mut groups: BTreeMap<&str, i64> = BTreeMap::new();
        for t in &tables {
            *groups.entry(&t.schema).or_default() += t.total();
        }
        let mut groups: Vec<(String, i64)> = groups
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect();
        groups.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
        Volume {
            total,
            data,
            index,
            toast: toast.then_some(toast_sum),
            other: total - sum,
            tables,
            groups,
            groups_label: "schema",
        }
    }
}

/// Room that could be handed back, and the disk around it.
#[derive(Clone, Debug, Default)]
pub struct Free {
    /// Estimated bytes held by dead rows or free pages.
    pub reclaimable: Option<i64>,
    pub how: &'static str,
    /// SQLite: file size, page size and free pages.
    pub file: Option<(i64, i64, i64)>,
    /// Free and total bytes of the disk that holds the data, when layers can see it.
    pub disk: Option<(u64, u64)>,
}

/// One line of the database server panel.
pub type Fact = (&'static str, Panel<String>);

/// A table's growth between two snapshots.
#[derive(Clone, Debug, PartialEq)]
pub struct Growth {
    pub schema: String,
    pub name: String,
    pub from: i64,
    pub to: i64,
}

impl Growth {
    pub fn change(&self) -> i64 {
        self.to - self.from
    }
    /// Percent change; none for a table that started empty.
    pub fn percent(&self) -> Option<f64> {
        (self.from > 0).then(|| (self.to - self.from) as f64 * 100.0 / self.from as f64)
    }
}

/// Tables that grew most from `first` to `last`, by absolute change. A table
/// only in `last` counts from zero; one that shrank or vanished is left out.
pub fn top_growth(
    first: &[(String, String, i64)],
    last: &[(String, String, i64)],
    n: usize,
) -> Vec<Growth> {
    let before: BTreeMap<(&str, &str), i64> = first
        .iter()
        .map(|(s, t, b)| ((s.as_str(), t.as_str()), *b))
        .collect();
    let mut out: Vec<Growth> = last
        .iter()
        .map(|(s, t, b)| Growth {
            schema: s.clone(),
            name: t.clone(),
            from: before.get(&(s.as_str(), t.as_str())).copied().unwrap_or(0),
            to: *b,
        })
        .filter(|g| g.change() > 0)
        .collect();
    out.sort_by(|a, b| b.change().cmp(&a.change()).then(a.name.cmp(&b.name)));
    out.truncate(n);
    out
}

/// Least-squares line through (time, bytes) points.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Trend {
    /// Bytes per second.
    pub slope: f64,
    pub intercept: f64,
}

impl Trend {
    pub fn at(&self, t: f64) -> f64 {
        self.slope * t + self.intercept
    }
}

/// Points needed before a projection is drawn.
pub const PROJECTION_MIN_POINTS: usize = 6;
/// And the span of time they must cover.
pub const PROJECTION_MIN_SPAN: i64 = 12 * 3600;

/// A straight-line trend, only when there is enough history to mean anything.
pub fn trend(points: &[(i64, i64)]) -> Option<Trend> {
    if points.len() < PROJECTION_MIN_POINTS {
        return None;
    }
    let (t0, t1) = (points.first()?.0, points.last()?.0);
    if t1 - t0 < PROJECTION_MIN_SPAN {
        return None;
    }
    let n = points.len() as f64;
    // Centre the times so large epoch values keep their precision.
    let mean_t = points.iter().map(|p| (p.0 - t0) as f64).sum::<f64>() / n;
    let mean_y = points.iter().map(|p| p.1 as f64).sum::<f64>() / n;
    let (mut num, mut den) = (0.0, 0.0);
    for &(t, y) in points {
        let dt = (t - t0) as f64 - mean_t;
        num += dt * (y as f64 - mean_y);
        den += dt * dt;
    }
    if den == 0.0 {
        return None;
    }
    let slope = num / den;
    // Express the intercept against t = 0 (epoch seconds).
    let intercept = mean_y - slope * (mean_t + t0 as f64);
    Some(Trend { slope, intercept })
}

/// How long samples are kept at full rate, then one a day, then not at all.
pub const KEEP_ALL_SECS: i64 = 90 * 86_400;
pub const KEEP_DAILY_SECS: i64 = 2 * 365 * 86_400;

/// Which samples (by time, ascending) to delete: everything within 90 days
/// stays; older ones keep the first sample of each UTC day; older than two
/// years go.
pub fn to_prune(times: &[i64], now: i64) -> Vec<i64> {
    let mut out = Vec::new();
    let mut last_day = None;
    for &t in times {
        let age = now - t;
        if age > KEEP_DAILY_SECS {
            out.push(t);
        } else if age > KEEP_ALL_SECS {
            let day = t.div_euclid(86_400);
            if last_day == Some(day) {
                out.push(t);
            }
            last_day = Some(day);
        }
    }
    out
}

/// Parse an interval like `30m`, `1h`, `2h30m` or `90` (minutes).
pub fn parse_interval(s: &str) -> Result<u64, String> {
    let s = s.trim();
    if s.is_empty() {
        return Ok(3600);
    }
    if let Ok(min) = s.parse::<u64>() {
        return check_interval(min * 60);
    }
    let (mut total, mut num) = (0u64, String::new());
    for c in s.chars() {
        if c.is_ascii_digit() {
            num.push(c);
            continue;
        }
        let n: u64 = num.parse().map_err(|_| format!("bad interval {s:?}"))?;
        num.clear();
        total += n * match c {
            's' => 1,
            'm' => 60,
            'h' => 3600,
            'd' => 86_400,
            _ => return Err(format!("bad interval {s:?}; use e.g. 30m, 1h or 6h")),
        };
    }
    if !num.is_empty() {
        return Err(format!("bad interval {s:?}; end with s, m, h or d"));
    }
    check_interval(total)
}

fn check_interval(secs: u64) -> Result<u64, String> {
    if secs < 300 {
        Err("the history interval must be at least 5 minutes".into())
    } else {
        Ok(secs)
    }
}

fn int(c: &Option<String>) -> Option<i64> {
    c.as_deref()?.trim().parse::<f64>().ok().map(|f| f as i64)
}
fn text(c: &Option<String>) -> String {
    c.clone().unwrap_or_default()
}
fn first(rows: Rows) -> Option<String> {
    rows.into_iter().next()?.into_iter().next()?
}

const PG_TABLES: &str = "SELECT n.nspname::text, c.relname::text, \
       (pg_table_size(c.oid) - COALESCE(pg_total_relation_size(NULLIF(c.reltoastrelid, 0)), 0))::text, \
       pg_indexes_size(c.oid)::text, \
       COALESCE(pg_total_relation_size(NULLIF(c.reltoastrelid, 0)), 0)::text, \
       CASE WHEN c.reltuples >= 0 THEN c.reltuples::bigint END::text, \
       s.n_live_tup::text, s.n_dead_tup::text \
     FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
     LEFT JOIN pg_stat_all_tables s ON s.relid = c.oid \
     WHERE c.relkind IN ('r', 'm') AND n.nspname !~ '^pg_' AND n.nspname <> 'information_schema'";

const MY_TABLES: &str = "SELECT CAST(TABLE_SCHEMA AS CHAR), CAST(TABLE_NAME AS CHAR), \
       CAST(DATA_LENGTH AS CHAR), CAST(INDEX_LENGTH AS CHAR), CAST(TABLE_ROWS AS CHAR), \
       CAST(DATA_FREE AS CHAR) \
     FROM information_schema.TABLES WHERE TABLE_TYPE = 'BASE TABLE' \
       AND TABLE_SCHEMA NOT IN ('mysql', 'sys', 'performance_schema', 'information_schema')";

impl Pool {
    /// The tables of one database with their sizes.
    /// PostgreSQL: every user schema. MySQL: the one schema. SQLite: the file.
    pub async fn table_sizes(
        &self,
        db: &str,
        sqlite_path: Option<&Path>,
    ) -> Result<Vec<TableSize>, String> {
        match self.engine() {
            Engine::Postgres => {
                let rows = self.catalog(PG_TABLES, vec![]).await?;
                Ok(rows
                    .iter()
                    .map(|r| {
                        let data = int(&r[2]).unwrap_or(0);
                        let (live, dead) = (int(&r[6]).unwrap_or(0), int(&r[7]).unwrap_or(0));
                        TableSize {
                            schema: text(&r[0]),
                            name: text(&r[1]),
                            data,
                            index: int(&r[3]).unwrap_or(0),
                            toast: int(&r[4]).unwrap_or(0),
                            rows: int(&r[5]),
                            rows_exact: false,
                            reclaimable: dead_bytes(data, live, dead),
                        }
                    })
                    .collect())
            }
            Engine::Mysql => {
                let q = format!("{MY_TABLES} AND TABLE_SCHEMA = ?");
                let rows = self.catalog(&q, vec![Some(db.to_string())]).await?;
                Ok(rows.iter().map(|r| my_table(r)).collect())
            }
            Engine::Sqlite => self.sqlite_tables(sqlite_path).await,
        }
    }

    /// SQLite page usage per table from `dbstat`, which reads every page,
    /// so only for files up to [`SQLITE_SCAN_LIMIT`].
    async fn sqlite_tables(&self, path: Option<&Path>) -> Result<Vec<TableSize>, String> {
        let (size, _, _) = self.sqlite_pages().await?;
        if size > SQLITE_SCAN_LIMIT {
            return Err(format!(
                "the file is over {} and per-table sizes would read all of it",
                crate::views::bytes(SQLITE_SCAN_LIMIT)
            ));
        }
        let rows = self
            .rows(
                "SELECT CAST(COALESCE(m.tbl_name, s.name) AS TEXT), CAST(COALESCE(m.type, 'table') AS TEXT), \
                   CAST(s.pgsize AS TEXT) \
                 FROM dbstat AS s LEFT JOIN sqlite_schema AS m ON m.name = s.name \
                 WHERE s.aggregate = TRUE \
                   AND COALESCE(m.tbl_name, s.name) NOT LIKE 'sqlite\\_%' ESCAPE '\\'",
                vec![],
            )
            .await?;
        let mut by: BTreeMap<String, TableSize> = BTreeMap::new();
        for r in &rows {
            let name = text(&r[0]);
            let t = by.entry(name.clone()).or_insert_with(|| TableSize {
                schema: "main".into(),
                name,
                ..TableSize::default()
            });
            let bytes = int(&r[2]).unwrap_or(0);
            if r[1].as_deref() == Some("index") {
                t.index += bytes;
            } else {
                t.data += bytes;
            }
        }
        let exact = size <= SQLITE_COUNT_LIMIT;
        let stat1 = if exact {
            BTreeMap::new()
        } else {
            self.sqlite_stat1().await
        };
        let _ = path;
        for t in by.values_mut() {
            if exact {
                let q = format!(
                    "SELECT CAST(COUNT(*) AS TEXT) FROM {}",
                    crate::sql::quote_ident(Engine::Sqlite, &t.name)
                );
                t.rows = self
                    .rows(q, vec![])
                    .await
                    .ok()
                    .and_then(first)
                    .and_then(|v| v.parse().ok());
                t.rows_exact = t.rows.is_some();
            } else {
                t.rows = stat1.get(&t.name).copied();
            }
        }
        Ok(by.into_values().collect())
    }

    /// Row estimates that ANALYZE left in `sqlite_stat1`, if any.
    async fn sqlite_stat1(&self) -> BTreeMap<String, i64> {
        let q = "SELECT CAST(tbl AS TEXT), CAST(MAX(CAST(stat AS INTEGER)) AS TEXT) FROM sqlite_stat1 GROUP BY tbl";
        self.rows(q, vec![])
            .await
            .unwrap_or_default()
            .iter()
            .filter_map(|r| Some((text(&r[0]), int(&r[1])?)))
            .collect()
    }

    /// SQLite file size, page size and free (reclaimable) pages.
    pub async fn sqlite_pages(&self) -> Result<(i64, i64, i64), String> {
        let rows = self
            .rows(
                "SELECT CAST(c.page_count AS TEXT), CAST(s.page_size AS TEXT), CAST(f.freelist_count AS TEXT) \
                 FROM pragma_page_count() AS c, pragma_page_size() AS s, pragma_freelist_count() AS f",
                vec![],
            )
            .await?;
        let r = rows.first().ok_or("no page counts")?;
        let (pages, size, free) = (
            int(&r[0]).unwrap_or(0),
            int(&r[1]).unwrap_or(0),
            int(&r[2]).unwrap_or(0),
        );
        Ok((pages * size, size, free))
    }

    /// The engine's own figure for the whole database.
    pub async fn database_size(&self, db: &str) -> Result<Option<i64>, String> {
        match self.engine() {
            Engine::Postgres => Ok(first(
                self.catalog("SELECT pg_database_size(current_database())::text", vec![])
                    .await?,
            )
            .and_then(|v| v.parse().ok())),
            // MySQL reports per table only.
            Engine::Mysql => {
                let _ = db;
                Ok(None)
            }
            Engine::Sqlite => Ok(Some(self.sqlite_pages().await?.0)),
        }
    }

    /// Size of every database on the server (PostgreSQL) or schema (MySQL)
    /// the user can see. Databases the user may not open are left out.
    pub async fn database_sizes(&self) -> Result<Vec<(String, i64)>, String> {
        let rows = match self.engine() {
            Engine::Postgres => {
                self.catalog(
                    "SELECT datname::text, pg_database_size(datname)::text FROM pg_database \
                     WHERE datallowconn AND NOT datistemplate AND has_database_privilege(datname, 'CONNECT')",
                    vec![],
                )
                .await?
            }
            Engine::Mysql => {
                self.catalog(
                        "SELECT s, CAST(SUM(d) AS CHAR) FROM (SELECT CAST(TABLE_SCHEMA AS CHAR) AS s, \
                           COALESCE(DATA_LENGTH, 0) + COALESCE(INDEX_LENGTH, 0) AS d FROM information_schema.TABLES \
                           WHERE TABLE_TYPE = 'BASE TABLE' AND TABLE_SCHEMA NOT IN \
                           ('mysql', 'sys', 'performance_schema', 'information_schema')) AS t GROUP BY s",
                    vec![],
                )
                .await?
            }
            Engine::Sqlite => return Err("one file holds one database".into()),
        };
        let mut out: Vec<(String, i64)> = rows
            .iter()
            .filter_map(|r| Some((text(&r[0]), int(&r[1])?)))
            .collect();
        out.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
        Ok(out)
    }

    /// Facts about the database server, each read on its own so one refusal
    /// does not hide the rest.
    pub async fn server_facts(&self, cfg: &ConnConfig) -> Vec<Fact> {
        let one = |q: &'static str| async move {
            first(self.catalog(q, vec![]).await?).ok_or_else(|| "not reported".to_string())
        };
        let mut out: Vec<Fact> = Vec::new();
        match self.engine() {
            Engine::Postgres => {
                let items: [(&'static str, &'static str); 13] = [
                    ("Version", "SELECT version()"),
                    (
                        "Uptime",
                        "SELECT extract(epoch FROM now() - pg_postmaster_start_time())::bigint::text",
                    ),
                    (
                        "Role",
                        "SELECT CASE WHEN pg_is_in_recovery() THEN 'standby (read-only replica)' ELSE 'primary' END",
                    ),
                    (
                        "Connections",
                        "SELECT (SELECT count(*) FROM pg_stat_activity)::text || ' of ' || current_setting('max_connections')",
                    ),
                    ("Encoding", "SELECT current_setting('server_encoding')"),
                    (
                        "Collation",
                        "SELECT datcollate::text FROM pg_database WHERE datname = current_database()",
                    ),
                    ("shared_buffers", "SELECT current_setting('shared_buffers')"),
                    ("work_mem", "SELECT current_setting('work_mem')"),
                    (
                        "maintenance_work_mem",
                        "SELECT current_setting('maintenance_work_mem')",
                    ),
                    (
                        "effective_cache_size",
                        "SELECT current_setting('effective_cache_size')",
                    ),
                    ("Time zone", "SELECT current_setting('TimeZone')"),
                    ("Data directory", "SELECT current_setting('data_directory')"),
                    ("Config file", "SELECT current_setting('config_file')"),
                ];
                for (label, q) in items {
                    let mut v = one(q).await;
                    if label == "Uptime" {
                        v = v.map(|s| s.parse::<u64>().map(duration).unwrap_or(s));
                    }
                    out.push((label, Panel::from_result(v)));
                }
            }
            Engine::Mysql => {
                let items: [(&'static str, &'static str); 12] = [
                    (
                        "Version",
                        "SELECT CAST(CONCAT(VERSION(), ' ', @@version_comment) AS CHAR)",
                    ),
                    (
                        "Uptime",
                        "SELECT CAST(VARIABLE_VALUE AS CHAR) FROM performance_schema.global_status WHERE VARIABLE_NAME = 'Uptime'",
                    ),
                    (
                        "Role",
                        "SELECT CAST(IF(@@read_only OR @@super_read_only, 'read-only (often a replica)', 'read-write') AS CHAR)",
                    ),
                    (
                        "Connections",
                        "SELECT CAST(CONCAT((SELECT VARIABLE_VALUE FROM performance_schema.global_status WHERE VARIABLE_NAME = 'Threads_connected'), ' of ', @@max_connections) AS CHAR)",
                    ),
                    ("Max connections", "SELECT CAST(@@max_connections AS CHAR)"),
                    (
                        "Character set",
                        "SELECT CAST(@@character_set_server AS CHAR)",
                    ),
                    ("Collation", "SELECT CAST(@@collation_server AS CHAR)"),
                    (
                        "innodb_buffer_pool_size",
                        "SELECT CAST(@@innodb_buffer_pool_size AS CHAR)",
                    ),
                    (
                        "max_allowed_packet",
                        "SELECT CAST(@@max_allowed_packet AS CHAR)",
                    ),
                    ("Time zone", "SELECT CAST(@@time_zone AS CHAR)"),
                    ("Server id", "SELECT CAST(@@server_id AS CHAR)"),
                    ("Data directory", "SELECT CAST(@@datadir AS CHAR)"),
                ];
                for (label, q) in items {
                    let mut v = one(q).await;
                    match label {
                        "Uptime" => v = v.map(|s| s.parse::<u64>().map(duration).unwrap_or(s)),
                        "innodb_buffer_pool_size" | "max_allowed_packet" => {
                            v = v.map(|s| s.parse::<i64>().map(crate::views::bytes).unwrap_or(s))
                        }
                        _ => {}
                    }
                    // A server without performance_schema still has the variable.
                    if label == "Connections" && v.is_err() {
                        continue;
                    }
                    if label == "Max connections"
                        && out
                            .iter()
                            .any(|(l, p)| *l == "Connections" && p.ready().is_some())
                    {
                        continue;
                    }
                    out.push((label, Panel::from_result(v)));
                }
            }
            Engine::Sqlite => {
                let items: [(&'static str, &'static str); 5] = [
                    ("Version", "SELECT 'SQLite ' || sqlite_version()"),
                    (
                        "Journal mode",
                        "SELECT CAST(journal_mode AS TEXT) FROM pragma_journal_mode()",
                    ),
                    (
                        "Encoding",
                        "SELECT CAST(encoding AS TEXT) FROM pragma_encoding()",
                    ),
                    (
                        "Page size",
                        "SELECT CAST(page_size AS TEXT) FROM pragma_page_size()",
                    ),
                    (
                        "Auto-vacuum",
                        "SELECT CASE auto_vacuum WHEN 0 THEN 'off' WHEN 1 THEN 'full' ELSE 'incremental' END FROM pragma_auto_vacuum()",
                    ),
                ];
                for (label, q) in items {
                    let mut v = self
                        .rows(q, vec![])
                        .await
                        .and_then(|r| first(r).ok_or("not reported".into()));
                    if label == "Page size" {
                        v = v.map(|s| s.parse::<i64>().map(crate::views::bytes).unwrap_or(s));
                    }
                    out.push((label, Panel::from_result(v)));
                }
                if let Some(p) = &cfg.path {
                    out.push(("File", Panel::Ready(p.display().to_string())));
                }
                out.push((
                    "Opened",
                    Panel::Ready(
                        if cfg.read_only {
                            "read-only"
                        } else {
                            "read-write"
                        }
                        .into(),
                    ),
                ));
            }
        }
        out
    }
}

fn my_table(r: &[Option<String>]) -> TableSize {
    TableSize {
        schema: text(&r[0]),
        name: text(&r[1]),
        data: int(&r[2]).unwrap_or(0),
        index: int(&r[3]).unwrap_or(0),
        toast: 0,
        rows: int(&r[4]),
        rows_exact: false,
        reclaimable: int(&r[5]),
    }
}

/// Space held by dead rows, as their share of the table's pages.
pub fn dead_bytes(data: i64, live: i64, dead: i64) -> Option<i64> {
    if live + dead <= 0 {
        return None;
    }
    Some((data as f64 * dead as f64 / (live + dead) as f64).round() as i64)
}

/// 93784 seconds as "1 day 2 h".
pub fn duration(secs: u64) -> String {
    let (d, h, m) = (secs / 86_400, secs % 86_400 / 3600, secs % 3600 / 60);
    match (d, h) {
        (0, 0) => format!("{m} min"),
        (0, _) => format!("{h} h {m} min"),
        (1, _) => format!("1 day {h} h"),
        _ => format!("{d} days {h} h"),
    }
}

/// Reclaimable space and the disk around it, as far as the engine tells.
pub fn free_space(
    engine: Engine,
    volume: Option<&Volume>,
    sqlite: Option<(i64, i64, i64)>,
    disk: Option<(u64, u64)>,
) -> Free {
    match engine {
        Engine::Sqlite => Free {
            reclaimable: sqlite.map(|(_, page, free)| page * free),
            how: "free pages inside the file; VACUUM hands them back to the disk",
            file: sqlite,
            disk,
        },
        Engine::Postgres => Free {
            reclaimable: volume.map(|v| v.tables.iter().filter_map(|t| t.reclaimable).sum()),
            how: "estimated from dead rows (pg_stat_all_tables) as their share of each table; VACUUM makes it reusable, VACUUM FULL returns it",
            file: None,
            disk: None,
        },
        Engine::Mysql => Free {
            reclaimable: volume.map(|v| v.tables.iter().filter_map(|t| t.reclaimable).sum()),
            how: "DATA_FREE of each table; with a shared tablespace the same free space can be counted for several tables",
            file: None,
            disk: None,
        },
    }
}

// ---- this machine -------------------------------------------------------------

/// What the machine running layers reports about itself.
#[derive(Clone, Debug, Default)]
pub struct Host {
    pub os: String,
    pub kernel: String,
    pub arch: String,
    pub cpus: usize,
    pub cpu_model: String,
    pub memory_total: u64,
    pub memory_used: u64,
    pub load: (f64, f64, f64),
    pub uptime: u64,
    pub disks: Vec<Disk>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Disk {
    pub mount: String,
    pub fs: String,
    pub total: u64,
    pub free: u64,
}

/// File systems that are not real storage, or that repeat another disk.
fn real_disk(fs: &str) -> bool {
    !matches!(
        fs,
        "overlay"
            | "tmpfs"
            | "devtmpfs"
            | "squashfs"
            | "proc"
            | "sysfs"
            | "cgroup"
            | "cgroup2"
            | "nsfs"
            | "autofs"
            | "ramfs"
    )
}

pub fn host() -> Host {
    use sysinfo::{CpuRefreshKind, Disks, RefreshKind, System};
    let sys = System::new_with_specifics(
        RefreshKind::nothing()
            .with_memory(sysinfo::MemoryRefreshKind::everything())
            .with_cpu(CpuRefreshKind::nothing()),
    );
    let load = System::load_average();
    Host {
        os: System::long_os_version()
            .or_else(System::name)
            .unwrap_or_default(),
        kernel: System::kernel_version().unwrap_or_default(),
        arch: System::cpu_arch(),
        cpus: sys.cpus().len(),
        cpu_model: sys
            .cpus()
            .first()
            .map(|c| c.brand().trim().to_string())
            .unwrap_or_default(),
        memory_total: sys.total_memory(),
        memory_used: sys.used_memory(),
        load: (load.one, load.five, load.fifteen),
        uptime: System::uptime(),
        disks: disks(&Disks::new_with_refreshed_list()),
    }
}

fn disks(list: &sysinfo::Disks) -> Vec<Disk> {
    let mut seen = std::collections::HashSet::new();
    let mut out: Vec<Disk> = list
        .list()
        .iter()
        .filter(|d| d.total_space() > 0 && real_disk(&d.file_system().to_string_lossy()))
        // The same device mounted twice (bind mounts) is shown once.
        .filter(|d| seen.insert((d.name().to_os_string(), d.total_space())))
        .map(|d| Disk {
            mount: d.mount_point().display().to_string(),
            fs: d.file_system().to_string_lossy().into_owned(),
            total: d.total_space(),
            free: d.available_space(),
        })
        .collect();
    out.sort_by(|a, b| a.mount.cmp(&b.mount));
    out
}

/// Free and total bytes of the disk holding `path`: the mount with the
/// longest matching prefix.
pub fn disk_of(path: &Path) -> Option<(u64, u64)> {
    let path: PathBuf = std::fs::canonicalize(path).ok()?;
    let list = sysinfo::Disks::new_with_refreshed_list();
    list.list()
        .iter()
        .filter(|d| path.starts_with(d.mount_point()))
        .max_by_key(|d| d.mount_point().as_os_str().len())
        .map(|d| (d.available_space(), d.total_space()))
}

/// The figures one history snapshot keeps: total size and per-table sizes.
/// A SQLite file too large to scan still gets its total.
pub async fn snapshot(
    pool: &Pool,
    cfg: &ConnConfig,
    db: &str,
) -> Result<(i64, Vec<TableSize>), String> {
    let tables = match pool.table_sizes(db, cfg.path.as_deref()).await {
        Ok(t) => t,
        Err(_) if cfg.engine == Engine::Sqlite => vec![],
        Err(e) => return Err(e),
    };
    let total = pool
        .database_size(db)
        .await?
        .unwrap_or_else(|| tables.iter().map(TableSize::total).sum());
    Ok((total, tables))
}

/// Whether a host name points at this machine.
pub fn is_local_host(host: &str) -> bool {
    matches!(host, "localhost" | "127.0.0.1" | "::1" | "")
        || host.starts_with("127.")
        || host.starts_with('/')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(schema: &str, name: &str, data: i64, index: i64, toast: i64) -> TableSize {
        TableSize {
            schema: schema.into(),
            name: name.into(),
            data,
            index,
            toast,
            ..TableSize::default()
        }
    }

    #[test]
    fn volume_totals_and_groups() {
        let v = Volume::from_tables(
            vec![
                t("a", "x", 100, 50, 10),
                t("b", "y", 400, 0, 0),
                t("a", "z", 1, 1, 0),
            ],
            Some(1000),
            true,
        );
        assert_eq!(
            (v.total, v.data, v.index, v.toast, v.other),
            (1000, 501, 51, Some(10), 438)
        );
        assert_eq!(v.tables[0].name, "y");
        assert_eq!(v.groups, vec![("b".into(), 400), ("a".into(), 162)]);
        // A reported total below the sum (stale estimates) never goes negative.
        let v = Volume::from_tables(vec![t("a", "x", 100, 0, 0)], Some(10), false);
        assert_eq!((v.total, v.other, v.toast), (100, 0, None));
        let v = Volume::from_tables(vec![], None, false);
        assert_eq!(v.total, 0);
    }

    #[test]
    fn growth_ranks_by_absolute_change() {
        let s = |n: &str, b| ("s".to_string(), n.to_string(), b);
        let g = top_growth(
            &[s("a", 100), s("b", 10), s("c", 50)],
            &[s("a", 150), s("b", 40), s("c", 20), s("d", 5)],
            10,
        );
        let names: Vec<_> = g.iter().map(|g| g.name.as_str()).collect();
        assert_eq!(names, ["a", "b", "d"]);
        assert_eq!(g[0].percent(), Some(50.0));
        assert_eq!(g[1].percent(), Some(300.0));
        assert_eq!(g[2].percent(), None, "new table has no percent");
        assert_eq!(
            top_growth(&[s("a", 1)], &[s("a", 9), s("b", 9)], 1).len(),
            1
        );
        // The same table name in two schemas is two tables.
        let g = top_growth(
            &[("x".into(), "t".into(), 5)],
            &[("y".into(), "t".into(), 6)],
            5,
        );
        assert_eq!(g[0].from, 0);
    }

    #[test]
    fn trend_needs_enough_points_and_time() {
        let h = 3600;
        let line: Vec<(i64, i64)> = (0..8)
            .map(|i| (1_700_000_000 + i * 2 * h, 1000 + i * 2 * h * 3))
            .collect();
        let tr = trend(&line).unwrap();
        assert!((tr.slope - 3.0).abs() < 1e-6, "{tr:?}");
        let end = line.last().unwrap().0 as f64;
        assert!((tr.at(end) - line.last().unwrap().1 as f64).abs() < 1.0);
        assert!(trend(&line[..5]).is_none(), "too few points");
        let short: Vec<(i64, i64)> = (0..10).map(|i| (i * 60, i)).collect();
        assert!(trend(&short).is_none(), "too short a span");
        let flat: Vec<(i64, i64)> = (0..8).map(|i| (i * 2 * h, 7)).collect();
        assert_eq!(trend(&flat).unwrap().slope, 0.0);
    }

    #[test]
    fn retention_keeps_recent_then_daily() {
        let day = 86_400;
        let now = 1000 * day;
        let mut times = vec![];
        // Three years of samples every 8 hours.
        let mut t = now - 3 * 365 * day;
        while t <= now {
            times.push(t);
            t += 8 * 3600;
        }
        let gone = to_prune(&times, now);
        let kept: Vec<i64> = times
            .iter()
            .copied()
            .filter(|t| !gone.contains(t))
            .collect();
        assert!(kept.iter().all(|t| now - t <= KEEP_DAILY_SECS));
        let recent = kept.iter().filter(|t| now - **t <= KEEP_ALL_SECS).count();
        assert_eq!(
            recent,
            times.iter().filter(|t| now - **t <= KEEP_ALL_SECS).count()
        );
        let old: Vec<i64> = kept
            .iter()
            .copied()
            .filter(|t| now - t > KEEP_ALL_SECS)
            .collect();
        let mut days: Vec<i64> = old.iter().map(|t| t.div_euclid(day)).collect();
        let n = days.len();
        days.dedup();
        assert_eq!(days.len(), n, "one sample per old day");
        assert!(to_prune(&[], now).is_empty());
    }

    #[test]
    fn intervals() {
        assert_eq!(parse_interval(""), Ok(3600));
        assert_eq!(parse_interval("1h"), Ok(3600));
        assert_eq!(parse_interval("2h30m"), Ok(9000));
        assert_eq!(parse_interval("15"), Ok(900));
        assert_eq!(parse_interval("1d"), Ok(86_400));
        assert!(parse_interval("1m").is_err());
        assert!(parse_interval("5x").is_err());
        assert!(parse_interval("h").is_err());
        assert!(parse_interval("10m5").is_err());
    }

    #[test]
    fn small_helpers() {
        assert_eq!(dead_bytes(1000, 75, 25), Some(250));
        assert_eq!(dead_bytes(1000, 0, 0), None);
        assert_eq!(duration(59), "0 min");
        assert_eq!(duration(3 * 3600 + 120), "3 h 2 min");
        assert_eq!(duration(86_400 + 7200), "1 day 2 h");
        assert_eq!(duration(5 * 86_400), "5 days 0 h");
        assert!(is_permission_error(
            "permission denied for function pg_ls_dir"
        ));
        assert!(is_permission_error(
            "Access denied; you need (at least one of) the PROCESS privilege(s)"
        ));
        assert!(!is_permission_error("relation does not exist"));
        assert!(
            is_local_host("127.0.0.1")
                && is_local_host("localhost")
                && !is_local_host("db.example.com")
        );
        assert!(real_disk("ext4") && !real_disk("overlay"));
        let r: Panel<i32> = Panel::from_result(Err(
            "must be superuser or have privileges of pg_read_all_settings".into(),
        ));
        assert!(matches!(r, Panel::Denied));
    }
}
