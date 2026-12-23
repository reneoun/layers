//! What is in the database: schemas, tables, columns, keys, routines. Also
//! works out which table row a result row stands for.

use crate::config::Engine;
use crate::db::{Cell, Pool, ResultSet, Rows, Source};
use crate::parse;
use crate::sql::{TypedCol, as_text, qualified, quote_ident, quote_literal};

#[derive(Clone, Debug)]
pub struct TableEntry {
    pub name: String,
    pub kind: String,
    pub rows: Option<i64>,
    pub exact: bool,
    pub data_bytes: Option<i64>,
    pub index_bytes: Option<i64>,
}

#[derive(Clone, Debug, Default)]
pub struct Column {
    pub name: String,
    pub data_type: String,
    /// PostgreSQL: the type text parameters are cast to. Empty for MySQL.
    /// Without its length: an explicit cast to `varchar(3)` would cut a longer
    /// value off silently, where plain assignment reports an error.
    pub cast: String,
    pub nullable: bool,
    pub default: Option<String>,
    pub extra: String,
    /// PostgreSQL: `pg_attribute.attnum`.
    attnum: i16,
}

impl Column {
    /// MySQL and SQLite columns that hold raw bytes. They are shown as hex, so their
    /// text form cannot be written back or used as a key.
    pub fn is_binary(&self) -> bool {
        let declared = self.data_type.to_ascii_lowercase();
        self.cast.is_empty()
            && [
                "binary",
                "varbinary",
                "blob",
                "tinyblob",
                "mediumblob",
                "longblob",
                "bit",
                "geometry",
                "vector",
            ]
            .iter()
            .any(|t| declared.split('(').next() == Some(t))
    }
}

#[derive(Clone, Debug)]
pub struct Index {
    pub name: String,
    pub definition: String,
    pub columns: Vec<String>,
    pub unique: bool,
    pub primary: bool,
}

#[derive(Clone, Debug)]
pub struct ForeignKey {
    pub name: String,
    pub columns: Vec<String>,
    pub ref_schema: String,
    pub ref_table: String,
    pub ref_columns: Vec<String>,
}

#[derive(Clone, Debug, Default)]
pub struct TableInfo {
    pub columns: Vec<Column>,
    pub primary_key: Vec<String>,
    pub indexes: Vec<Index>,
    pub foreign_keys: Vec<ForeignKey>,
    /// SQLite: the table has no primary key, so rows are addressed by this
    /// hidden column (`rowid`) instead. It is also the only entry of
    /// `primary_key`.
    pub rowid_key: Option<String>,
}

impl TableInfo {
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
    pub fn typed_columns(&self) -> Vec<TypedCol> {
        self.columns.iter().map(|c| self.typed(&c.name)).collect()
    }
    pub fn typed_pk(&self) -> Vec<TypedCol> {
        self.primary_key.iter().map(|n| self.typed(n)).collect()
    }
    /// Why single rows of this table cannot be addressed, if they cannot.
    pub fn no_row_key(&self) -> Option<&'static str> {
        if self.primary_key.is_empty() {
            return Some("the table has no primary key");
        }
        self.primary_key
            .iter()
            .any(|k| self.column(k).is_some_and(Column::is_binary))
            .then_some("the primary key holds binary data")
    }
}

/// A result set whose rows are proven to be rows of one table.
#[derive(Debug)]
pub struct Mapped {
    pub schema: String,
    pub table: String,
    pub info: TableInfo,
    /// Position of each primary key column in the result.
    pub key_positions: Vec<usize>,
    /// The table column behind each result column, where there is one.
    pub source_columns: Vec<Option<String>>,
}

/// Routines, sequences and so on: a dropdown on the table list.
pub struct ObjectGroup {
    pub title: &'static str,
    pub items: Vec<Object>,
    /// Label and SQL text for creating one.
    pub templates: Vec<(&'static str, String)>,
}

pub struct Object {
    pub name: String,
    pub detail: String,
    /// SQL that shows the definition.
    pub sql: String,
}

/// Maintenance actions on whole tables: key, label, destructive.
pub fn table_actions(e: Engine) -> &'static [(&'static str, &'static str, bool)] {
    match e {
        Engine::Postgres => &[
            ("analyze", "Analyze", false),
            ("vacuum", "Vacuum", false),
            ("truncate", "Truncate", true),
            ("drop", "Drop", true),
        ],
        Engine::Sqlite => &[
            ("analyze", "Analyze", false),
            ("truncate", "Empty", true),
            ("drop", "Drop", true),
        ],
        Engine::Mysql => &[
            ("analyze", "Analyze", false),
            ("optimize", "Optimize", false),
            ("check", "Check", false),
            ("repair", "Repair", false),
            ("truncate", "Truncate", true),
            ("drop", "Drop", true),
        ],
    }
}

/// The statements for a maintenance action on tables given as (name, kind).
pub fn table_action_sql(
    e: Engine,
    action: &str,
    schema: &str,
    tables: &[(String, String)],
) -> Result<Vec<String>, String> {
    if !table_actions(e).iter().any(|(k, _, _)| *k == action) {
        return Err("Unknown action.".into());
    }
    if tables.is_empty() {
        return Err("Select at least one table.".into());
    }
    let list = |kind: Option<&str>| -> Vec<String> {
        tables
            .iter()
            .filter(|(_, k)| kind.is_none_or(|want| k == want))
            .map(|(n, _)| qualified(e, schema, n))
            .collect()
    };
    if e == Engine::Sqlite {
        return sqlite_action_sql(action, schema, tables);
    }
    if action == "drop" {
        // Views first: they may depend on the tables.
        return Ok([
            ("view", "VIEW"),
            ("materialized view", "MATERIALIZED VIEW"),
            ("foreign table", "FOREIGN TABLE"),
            ("table", "TABLE"),
        ]
        .iter()
        .map(|(kind, word)| (list(Some(kind)), word))
        .filter(|(names, _)| !names.is_empty())
        .map(|(names, word)| format!("DROP {word} {}", names.join(", ")))
        .collect());
    }
    if let Some((name, kind)) = tables.iter().find(|(_, k)| k != "table") {
        return Err(format!(
            "{name} is a {kind}; {action} works on tables only."
        ));
    }
    let names = list(None);
    Ok(match (e, action) {
        (Engine::Mysql, "truncate") => names
            .iter()
            .map(|n| format!("TRUNCATE TABLE {n}"))
            .collect(),
        (Engine::Mysql, _) => vec![format!(
            "{} TABLE {}",
            action.to_uppercase(),
            names.join(", ")
        )],
        (Engine::Postgres, _) => vec![format!("{} {}", action.to_uppercase(), names.join(", "))],
        (Engine::Sqlite, _) => unreachable!("handled above"),
    })
}

/// SQLite takes one table per statement. Inside one transaction, so a failure
/// part way changes nothing.
fn sqlite_action_sql(
    action: &str,
    schema: &str,
    tables: &[(String, String)],
) -> Result<Vec<String>, String> {
    let e = Engine::Sqlite;
    let mut out = vec!["BEGIN".to_string()];
    if action == "drop" {
        // Views first: they may depend on the tables.
        for kind in ["view", "table"] {
            for (n, _) in tables.iter().filter(|(_, k)| k == kind) {
                out.push(format!(
                    "DROP {} {}",
                    kind.to_uppercase(),
                    qualified(e, schema, n)
                ));
            }
        }
    } else {
        for (name, kind) in tables {
            if kind != "table" {
                return Err(format!(
                    "{name} is a {kind}; {action} works on tables only."
                ));
            }
            let target = qualified(e, schema, name);
            out.push(match action {
                "truncate" => format!("DELETE FROM {target}"),
                _ => format!("ANALYZE {target}"),
            });
        }
    }
    out.push("COMMIT".to_string());
    Ok(out)
}

fn text(c: &Cell) -> String {
    c.clone().unwrap_or_default()
}

fn int(c: &Cell) -> Option<i64> {
    c.as_deref().and_then(|s| s.parse().ok())
}

fn json_list(c: &Cell) -> Vec<String> {
    c.as_deref()
        .and_then(|s| serde_json::from_str(s).ok())
        .unwrap_or_default()
}

fn first_col(rows: Rows) -> Vec<String> {
    rows.into_iter()
        .filter_map(|r| r.into_iter().next().flatten())
        .collect()
}

/// Group consecutive rows that share their first cell.
fn groups(rows: Rows) -> Vec<(String, Rows)> {
    let mut out: Vec<(String, Rows)> = Vec::new();
    for r in rows {
        let name = text(&r[0]);
        match out.last_mut() {
            Some((n, g)) if *n == name => g.push(r),
            _ => out.push((name, vec![r])),
        }
    }
    out
}

/// A foreign key with the schema and table it belongs to.
pub type OwnedKey = (String, String, ForeignKey);

/// One table as the graph needs it: names and types, nothing about rows.
#[derive(Clone, Debug, Default)]
pub struct GraphTable {
    pub schema: String,
    pub name: String,
    /// `table`, `view`, ...
    pub kind: String,
    /// Name, type, part of the primary key.
    pub columns: Vec<(String, String, bool)>,
}

/// Every table and foreign key that a graph can reach.
#[derive(Clone, Debug, Default)]
pub struct Relations {
    pub tables: Vec<GraphTable>,
    pub keys: Vec<OwnedKey>,
}

fn pg_foreign_keys(filter: &str) -> String {
    format!(
        "SELECT c.conname::text, \
           (SELECT json_agg(a.attname ORDER BY k.n)::text \
              FROM unnest(c.conkey) WITH ORDINALITY k(att, n) \
              JOIN pg_attribute a ON a.attrelid = c.conrelid AND a.attnum = k.att), \
           rn.nspname::text, rc.relname::text, \
           (SELECT json_agg(a.attname ORDER BY k.n)::text \
              FROM unnest(c.confkey) WITH ORDINALITY k(att, n) \
              JOIN pg_attribute a ON a.attrelid = c.confrelid AND a.attnum = k.att), \
           sn.nspname::text, sc.relname::text \
         FROM pg_constraint c JOIN pg_class rc ON rc.oid = c.confrelid \
         JOIN pg_namespace rn ON rn.oid = rc.relnamespace \
         JOIN pg_class sc ON sc.oid = c.conrelid \
         JOIN pg_namespace sn ON sn.oid = sc.relnamespace \
         WHERE c.contype = 'f' AND {filter} ORDER BY 6, 7, 1"
    )
}

fn pg_foreign_key(r: &[Cell]) -> OwnedKey {
    let key = ForeignKey {
        name: text(&r[0]),
        columns: json_list(&r[1]),
        ref_schema: text(&r[2]),
        ref_table: text(&r[3]),
        ref_columns: json_list(&r[4]),
    };
    (text(&r[5]), text(&r[6]), key)
}

fn my_foreign_keys(filter: &str) -> String {
    format!(
        "SELECT CAST(CONSTRAINT_NAME AS CHAR), CAST(COLUMN_NAME AS CHAR), \
           CAST(REFERENCED_TABLE_SCHEMA AS CHAR), CAST(REFERENCED_TABLE_NAME AS CHAR), \
           CAST(REFERENCED_COLUMN_NAME AS CHAR), CAST(TABLE_SCHEMA AS CHAR), CAST(TABLE_NAME AS CHAR) \
         FROM information_schema.KEY_COLUMN_USAGE \
         WHERE REFERENCED_TABLE_NAME IS NOT NULL AND {filter} \
         ORDER BY TABLE_SCHEMA, TABLE_NAME, CONSTRAINT_NAME, ORDINAL_POSITION"
    )
}

/// Join the one-row-per-column list of MySQL into one entry per key.
fn my_fold_keys(rows: Rows) -> Vec<OwnedKey> {
    let mut out: Vec<OwnedKey> = Vec::new();
    for r in rows {
        let (name, schema, table) = (text(&r[0]), text(&r[5]), text(&r[6]));
        match out.last_mut() {
            Some((s, t, k)) if *s == schema && *t == table && k.name == name => {
                k.columns.push(text(&r[1]));
                k.ref_columns.push(text(&r[4]));
            }
            _ => out.push((
                schema,
                table,
                ForeignKey {
                    name,
                    columns: vec![text(&r[1])],
                    ref_schema: text(&r[2]),
                    ref_table: text(&r[3]),
                    ref_columns: vec![text(&r[4])],
                },
            )),
        }
    }
    out
}

/// Join one-row-per-column results (schema, table, kind, column, type, key)
/// into one entry per table.
fn fold_tables(rows: Rows) -> Vec<GraphTable> {
    let mut out: Vec<GraphTable> = Vec::new();
    for r in rows {
        let (schema, name) = (text(&r[0]), text(&r[1]));
        if out
            .last()
            .is_none_or(|t| t.schema != schema || t.name != name)
        {
            out.push(GraphTable {
                schema,
                name,
                kind: text(&r[2]),
                columns: vec![],
            });
        }
        if let (Some(column), Some(t)) = (&r[3], out.last_mut()) {
            t.columns
                .push((column.clone(), text(&r[4]), r[5].as_deref() == Some("true")));
        }
    }
    out
}

const MY_SYSTEM: &str = "('mysql', 'sys', 'performance_schema', 'information_schema')";

impl Pool {
    /// Tables, columns and foreign keys for the graph of `schema`, in a fixed
    /// number of catalog queries however many tables there are. Keys that
    /// lead to other schemas bring those schemas' tables along.
    pub async fn relations(&self, schema: &str) -> Result<Relations, String> {
        let keys = match self.engine() {
            Engine::Postgres => {
                // Copies of a key on the partitions of a table are left out.
                let q = pg_foreign_keys("c.conparentid = 0 AND sn.nspname !~ '^pg_'");
                let rows = self.catalog(&q, vec![]).await?;
                rows.iter().map(|r| pg_foreign_key(r)).collect()
            }
            Engine::Mysql => {
                let q = my_foreign_keys("(TABLE_SCHEMA = ? OR REFERENCED_TABLE_SCHEMA = ?)");
                let me = Some(schema.to_string());
                let keys = my_fold_keys(self.catalog(&q, vec![me.clone(), me]).await?);
                if keys
                    .iter()
                    .all(|(s, _, k)| s == schema && k.ref_schema == schema)
                {
                    keys
                } else {
                    // Another database is involved, and a path may go on from there.
                    let q = my_foreign_keys(&format!("TABLE_SCHEMA NOT IN {MY_SYSTEM}"));
                    my_fold_keys(self.catalog(&q, vec![]).await?)
                }
            }
            Engine::Sqlite => return self.lite_relations().await,
        };
        let mut schemas = vec![schema.to_string()];
        for (s, _, k) in &keys {
            for name in [s, &k.ref_schema] {
                if !schemas.contains(name) {
                    schemas.push(name.clone());
                }
            }
        }
        let tables = match self.engine() {
            Engine::Postgres => {
                let q = "SELECT n.nspname::text, c.relname::text, \
                       CASE WHEN c.relispartition THEN 'partition' \
                            WHEN c.relkind = 'v' THEN 'view' WHEN c.relkind = 'm' THEN 'materialized view' \
                            WHEN c.relkind = 'f' THEN 'foreign table' ELSE 'table' END, \
                       a.attname::text, format_type(a.atttypid, a.atttypmod), \
                       COALESCE(a.attnum = ANY((i.indkey::int2[])[0:i.indnkeyatts - 1]), false)::text \
                     FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
                     LEFT JOIN pg_attribute a ON a.attrelid = c.oid AND a.attnum > 0 AND NOT a.attisdropped \
                     LEFT JOIN pg_index i ON i.indrelid = c.oid AND i.indisprimary \
                     WHERE c.relkind IN ('r','p','v','m','f') \
                       AND n.nspname IN (SELECT json_array_elements_text($1::json)) \
                     ORDER BY n.nspname, c.relname, a.attnum";
                let names = serde_json::to_string(&schemas).unwrap_or_default();
                let mut tables = fold_tables(self.catalog(q, vec![Some(names)]).await?);
                // Partitions are part of their parent unless a key names one.
                tables.retain(|t| {
                    t.kind != "partition"
                        || keys.iter().any(|(s, n, k)| {
                            (*s == t.schema && *n == t.name)
                                || (k.ref_schema == t.schema && k.ref_table == t.name)
                        })
                });
                tables
            }
            _ => {
                let marks = vec!["?"; schemas.len()].join(", ");
                let names: Vec<Cell> = schemas.iter().cloned().map(Some).collect();
                let q = format!(
                    "SELECT CAST(c.TABLE_SCHEMA AS CHAR), CAST(c.TABLE_NAME AS CHAR), \
                       CAST(CASE t.TABLE_TYPE WHEN 'BASE TABLE' THEN 'table' ELSE 'view' END AS CHAR), \
                       CAST(c.COLUMN_NAME AS CHAR), CAST(c.COLUMN_TYPE AS CHAR), \
                       CAST(IF(c.COLUMN_KEY = 'PRI', 'true', 'false') AS CHAR) \
                     FROM information_schema.COLUMNS c JOIN information_schema.TABLES t \
                       ON t.TABLE_SCHEMA = c.TABLE_SCHEMA AND t.TABLE_NAME = c.TABLE_NAME \
                     WHERE c.TABLE_SCHEMA IN ({marks}) \
                     ORDER BY c.TABLE_SCHEMA, c.TABLE_NAME, c.ORDINAL_POSITION"
                );
                fold_tables(self.catalog(&q, names).await?)
            }
        };
        Ok(Relations { tables, keys })
    }

    async fn lite_relations(&self) -> Result<Relations, String> {
        const NAMED: &str = "m.name NOT LIKE 'sqlite\\_%' ESCAPE '\\'";
        let columns = |kind: &str| {
            format!(
                "SELECT 'main', CAST(m.name AS TEXT), CAST(m.type AS TEXT), CAST(p.name AS TEXT), \
                   lower(CAST(p.type AS TEXT)), CASE WHEN p.pk > 0 THEN 'true' ELSE 'false' END \
                 FROM sqlite_schema m LEFT JOIN pragma_table_xinfo(m.name) p ON p.hidden <> 1 \
                 WHERE m.type = '{kind}' AND {NAMED} ORDER BY m.name, p.cid"
            )
        };
        let mut tables = fold_tables(self.catalog(&columns("table"), vec![]).await?);
        // A view over a dropped table makes its column list fail; keep the names.
        let views = match self.catalog(&columns("view"), vec![]).await {
            Ok(rows) => rows,
            Err(_) => {
                self.catalog(
                    &format!(
                        "SELECT 'main', CAST(m.name AS TEXT), 'view', NULL, NULL, NULL \
                         FROM sqlite_schema m WHERE m.type = 'view' AND {NAMED}"
                    ),
                    vec![],
                )
                .await?
            }
        };
        tables.extend(fold_tables(views));
        let rows = self
            .catalog(
                &format!(
                    "SELECT CAST(m.name AS TEXT), CAST(f.id AS TEXT), CAST(f.\"table\" AS TEXT), \
                       CAST(f.\"from\" AS TEXT), CAST(f.\"to\" AS TEXT), CAST(f.seq AS TEXT) \
                     FROM sqlite_schema m JOIN pragma_foreign_key_list(m.name) f \
                     WHERE m.type = 'table' AND {NAMED} ORDER BY m.name, f.id, f.seq"
                ),
                vec![],
            )
            .await?;
        let mut keys: Vec<OwnedKey> = Vec::new();
        for r in &rows {
            let (table, target) = (text(&r[0]), text(&r[2]));
            if text(&r[5]) == "0" {
                keys.push((
                    "main".into(),
                    table,
                    ForeignKey {
                        name: String::new(),
                        columns: vec![],
                        ref_schema: "main".into(),
                        ref_table: target,
                        ref_columns: vec![],
                    },
                ));
            }
            if let Some((_, _, k)) = keys.last_mut() {
                k.columns.push(text(&r[3]));
                k.ref_columns.extend(r[4].clone());
            }
        }
        for (_, _, k) in &mut keys {
            // SQLite foreign keys have no names.
            k.name = format!("{} -> {}", k.columns.join(", "), k.ref_table);
            if k.ref_columns.len() != k.columns.len() {
                // `REFERENCES parent` with no column list means its primary key.
                k.ref_columns = tables
                    .iter()
                    .find(|t| t.name.eq_ignore_ascii_case(&k.ref_table))
                    .map(|t| {
                        let pk = t.columns.iter().filter(|c| c.2);
                        pk.map(|c| c.0.clone()).collect()
                    })
                    .unwrap_or_default();
            }
        }
        Ok(Relations { tables, keys })
    }

    pub async fn version(&self) -> Result<String, String> {
        let q = match self.engine() {
            Engine::Postgres => "SELECT current_setting('server_version')",
            Engine::Mysql => "SELECT CAST(VERSION() AS CHAR)",
            Engine::Sqlite => "SELECT CAST(sqlite_version() AS TEXT)",
        };
        Ok(first_col(self.rows(q, vec![]).await?).concat())
    }

    /// Databases (PostgreSQL) or schemas (MySQL) on the server.
    pub async fn databases(&self) -> Result<Vec<String>, String> {
        let q = match self.engine() {
            Engine::Postgres => {
                "SELECT datname::text FROM pg_database WHERE datallowconn AND NOT datistemplate ORDER BY 1"
            }
            Engine::Mysql => {
                "SELECT CAST(SCHEMA_NAME AS CHAR) FROM information_schema.SCHEMATA ORDER BY 1"
            }
            // One file, one database. Attached files are not listed.
            Engine::Sqlite => "SELECT 'main'",
        };
        Ok(first_col(self.rows(q, vec![]).await?))
    }

    /// Schemas inside the connected PostgreSQL database, `public` first.
    pub async fn schemas(&self) -> Result<Vec<String>, String> {
        let q = "SELECT nspname::text FROM pg_namespace \
                 WHERE nspname !~ '^pg_' AND nspname <> 'information_schema' \
                 ORDER BY nspname <> 'public', 1";
        Ok(first_col(self.rows(q, vec![]).await?))
    }

    /// Tables and views with estimated row counts and sizes.
    async fn list_tables(&self, schema: &str) -> Result<Vec<TableEntry>, String> {
        let q = match self.engine() {
            Engine::Postgres => {
                "SELECT c.relname::text, \
                   CASE c.relkind WHEN 'v' THEN 'view' WHEN 'm' THEN 'materialized view' \
                     WHEN 'f' THEN 'foreign table' ELSE 'table' END, \
                   CASE WHEN c.reltuples >= 0 THEN c.reltuples::bigint END::text, \
                   CASE WHEN c.relkind IN ('r','m') THEN pg_table_size(c.oid) END::text, \
                   CASE WHEN c.relkind IN ('r','m') THEN pg_indexes_size(c.oid) END::text \
                 FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
                 WHERE n.nspname = $1 AND c.relkind IN ('r','p','v','m','f') AND NOT c.relispartition \
                 ORDER BY 1"
            }
            Engine::Mysql => {
                "SELECT CAST(TABLE_NAME AS CHAR), \
                   CAST(CASE TABLE_TYPE WHEN 'BASE TABLE' THEN 'table' ELSE 'view' END AS CHAR), \
                   CAST(TABLE_ROWS AS CHAR), CAST(DATA_LENGTH AS CHAR), CAST(INDEX_LENGTH AS CHAR) \
                 FROM information_schema.TABLES WHERE TABLE_SCHEMA = ? ORDER BY TABLE_NAME"
            }
            Engine::Sqlite => {
                "SELECT CAST(name AS TEXT), CASE WHEN type = 'view' THEN 'view' ELSE 'table' END, \
                   NULL, NULL, NULL \
                 FROM sqlite_schema WHERE type IN ('table', 'view') \
                   AND name NOT LIKE 'sqlite\\_%' ESCAPE '\\' ORDER BY name"
            }
        };
        let rows = self.rows(q, self.schema_params(schema)).await?;
        Ok(rows
            .iter()
            .map(|r| TableEntry {
                name: text(&r[0]),
                kind: text(&r[1]),
                rows: int(&r[2]),
                exact: false,
                data_bytes: int(&r[3]),
                index_bytes: int(&r[4]),
            })
            .collect())
    }

    /// The bind values of a query that lists a schema's tables. The SQLite
    /// queries read the one file and take none; any other schema name is empty.
    fn schema_params(&self, schema: &str) -> Vec<Cell> {
        match self.engine() {
            Engine::Sqlite => vec![],
            _ => vec![Some(schema.to_string())],
        }
    }

    /// Names and kinds only; cheap enough for the sidebar of every page.
    pub async fn table_names(&self, schema: &str) -> Result<Vec<(String, String)>, String> {
        let q = match self.engine() {
            Engine::Postgres => {
                "SELECT c.relname::text, \
                   CASE c.relkind WHEN 'v' THEN 'view' WHEN 'm' THEN 'materialized view' \
                     WHEN 'f' THEN 'foreign table' ELSE 'table' END \
                 FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
                 WHERE n.nspname = $1 AND c.relkind IN ('r','p','v','m','f') AND NOT c.relispartition \
                 ORDER BY 1"
            }
            Engine::Mysql => {
                "SELECT CAST(TABLE_NAME AS CHAR), \
                   CAST(CASE TABLE_TYPE WHEN 'BASE TABLE' THEN 'table' ELSE 'view' END AS CHAR) \
                 FROM information_schema.TABLES WHERE TABLE_SCHEMA = ? ORDER BY TABLE_NAME"
            }
            Engine::Sqlite => {
                "SELECT CAST(name AS TEXT), CASE WHEN type = 'view' THEN 'view' ELSE 'table' END \
                 FROM sqlite_schema WHERE type IN ('table', 'view') \
                   AND name NOT LIKE 'sqlite\\_%' ESCAPE '\\' ORDER BY name"
            }
        };
        let rows = self.rows(q, self.schema_params(schema)).await?;
        Ok(rows.iter().map(|r| (text(&r[0]), text(&r[1]))).collect())
    }

    /// The table list. Estimates are poor for small or freshly loaded tables,
    /// so those are counted exactly.
    pub async fn tables(&self, schema: &str) -> Result<Vec<TableEntry>, String> {
        let e = self.engine();
        let mut out = self.list_tables(schema).await?;
        for t in out.iter_mut().take(300) {
            if t.kind == "table" && t.rows.unwrap_or(0) < 20_000 {
                let q = format!(
                    "SELECT {} FROM {}",
                    as_text(e, "COUNT(*)"),
                    qualified(e, schema, &t.name)
                );
                if let Ok(r) = self.rows(q, vec![]).await
                    && let Some(n) = r.first().and_then(|r| int(&r[0]))
                {
                    t.rows = Some(n);
                    t.exact = true;
                }
            }
        }
        Ok(out)
    }

    pub async fn table_info(&self, schema: &str, table: &str) -> Result<TableInfo, String> {
        let names = vec![Some(schema.to_string()), Some(table.to_string())];
        match self.engine() {
            Engine::Postgres => self.pg_table_info(names).await,
            Engine::Mysql => self.my_table_info(names).await,
            Engine::Sqlite => self.lite_table_info(schema, table).await,
        }
    }

    async fn pg_table_info(&self, names: Vec<Cell>) -> Result<TableInfo, String> {
        const REL: &str = "(SELECT c.oid FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
                            WHERE n.nspname = $1 AND c.relname = $2)";
        let columns = self
            .rows(
                format!(
                    "SELECT a.attname::text, format_type(a.atttypid, a.atttypmod), \
                       (NOT a.attnotnull)::text, pg_get_expr(d.adbin, d.adrelid), \
                       CASE WHEN a.attidentity <> '' THEN 'identity' \
                            WHEN a.attgenerated <> '' THEN 'generated' ELSE '' END, \
                       a.attnum::text, format_type(a.atttypid, -1) \
                     FROM pg_attribute a \
                     LEFT JOIN pg_attrdef d ON d.adrelid = a.attrelid AND d.adnum = a.attnum \
                     WHERE a.attrelid = {REL} AND a.attnum > 0 AND NOT a.attisdropped \
                     ORDER BY a.attnum"
                ),
                names.clone(),
            )
            .await?
            .iter()
            .map(|r| Column {
                name: text(&r[0]),
                data_type: text(&r[1]),
                cast: text(&r[6]),
                nullable: r[2].as_deref() == Some("true"),
                default: r[3].clone(),
                extra: text(&r[4]),
                attnum: int(&r[5]).unwrap_or(0) as i16,
            })
            .collect::<Vec<_>>();
        if columns.is_empty() {
            return Ok(TableInfo::default());
        }
        let indexes: Vec<Index> = self
            .rows(
                format!(
                    "SELECT ic.relname::text, pg_get_indexdef(i.indexrelid), \
                       i.indisunique::text, i.indisprimary::text, \
                       (SELECT json_agg(a.attname ORDER BY k.n)::text \
                          FROM unnest(i.indkey::int2[]) WITH ORDINALITY k(att, n) \
                          JOIN pg_attribute a ON a.attrelid = i.indrelid AND a.attnum = k.att \
                         WHERE k.n <= i.indnkeyatts) \
                     FROM pg_index i JOIN pg_class ic ON ic.oid = i.indexrelid \
                     WHERE i.indrelid = {REL} ORDER BY i.indisprimary DESC, 1"
                ),
                names.clone(),
            )
            .await?
            .iter()
            .map(|r| Index {
                name: text(&r[0]),
                definition: text(&r[1]),
                unique: r[2].as_deref() == Some("true"),
                primary: r[3].as_deref() == Some("true"),
                columns: json_list(&r[4]),
            })
            .collect();
        let foreign_keys = self
            .rows(pg_foreign_keys(&format!("c.conrelid = {REL}")), names)
            .await?
            .iter()
            .map(|r| pg_foreign_key(r).2)
            .collect();
        let primary_key = indexes
            .iter()
            .find(|i| i.primary)
            .map(|i| i.columns.clone())
            .unwrap_or_default();
        Ok(TableInfo {
            columns,
            primary_key,
            indexes,
            foreign_keys,
            ..TableInfo::default()
        })
    }

    async fn my_table_info(&self, names: Vec<Cell>) -> Result<TableInfo, String> {
        let columns = self
            .rows(
                "SELECT CAST(COLUMN_NAME AS CHAR), CAST(COLUMN_TYPE AS CHAR), \
                   CAST(IS_NULLABLE AS CHAR), CAST(COLUMN_DEFAULT AS CHAR), CAST(EXTRA AS CHAR) \
                 FROM information_schema.COLUMNS WHERE TABLE_SCHEMA = ? AND TABLE_NAME = ? \
                 ORDER BY ORDINAL_POSITION",
                names.clone(),
            )
            .await?
            .iter()
            .map(|r| Column {
                name: text(&r[0]),
                data_type: text(&r[1]),
                cast: String::new(),
                nullable: r[2].as_deref() == Some("YES"),
                default: r[3].clone(),
                extra: text(&r[4]),
                attnum: 0,
            })
            .collect::<Vec<_>>();
        if columns.is_empty() {
            return Ok(TableInfo::default());
        }
        let rows = self
            .rows(
                "SELECT CAST(INDEX_NAME AS CHAR), CAST(COLUMN_NAME AS CHAR), CAST(NON_UNIQUE AS CHAR) \
                 FROM information_schema.STATISTICS WHERE TABLE_SCHEMA = ? AND TABLE_NAME = ? \
                 ORDER BY INDEX_NAME <> 'PRIMARY', INDEX_NAME, SEQ_IN_INDEX",
                names.clone(),
            )
            .await?;
        let indexes: Vec<Index> = groups(rows)
            .into_iter()
            .map(|(name, parts)| {
                let unique = parts[0][2].as_deref() == Some("0");
                let shown: Vec<String> = parts
                    .iter()
                    .map(|r| r[1].clone().unwrap_or_else(|| "(expression)".into()))
                    .collect();
                Index {
                    primary: name == "PRIMARY",
                    definition: format!(
                        "{}({})",
                        if unique { "UNIQUE " } else { "" },
                        shown.join(", ")
                    ),
                    columns: parts.iter().filter_map(|r| r[1].clone()).collect(),
                    unique,
                    name,
                }
            })
            .collect();
        let rows = self
            .rows(
                my_foreign_keys("TABLE_SCHEMA = ? AND TABLE_NAME = ?"),
                names,
            )
            .await?;
        let foreign_keys = my_fold_keys(rows).into_iter().map(|k| k.2).collect();
        let primary_key = indexes
            .iter()
            .find(|i| i.primary)
            .map(|i| i.columns.clone())
            .unwrap_or_default();
        Ok(TableInfo {
            columns,
            primary_key,
            indexes,
            foreign_keys,
            ..TableInfo::default()
        })
    }

    async fn lite_table_info(&self, schema: &str, table: &str) -> Result<TableInfo, String> {
        let at = || vec![Some(table.to_string()), Some(schema.to_string())];
        // `type` is table, view, virtual or shadow; `wr` is 1 for WITHOUT ROWID.
        let kind = self
            .rows(
                "SELECT CAST(type AS TEXT), CAST(wr AS TEXT) FROM pragma_table_list \
                 WHERE schema = ?2 AND name = ?1",
                at(),
            )
            .await?;
        let Some(kind) = kind.first() else {
            return Ok(TableInfo::default());
        };
        let is_table = text(&kind[0]) == "table";
        let has_rowid = is_table && text(&kind[1]) != "1";
        let raw = self
            .rows(
                "SELECT CAST(name AS TEXT), CAST(type AS TEXT), CAST(\"notnull\" AS TEXT), \
                   CAST(dflt_value AS TEXT), CAST(pk AS TEXT), CAST(hidden AS TEXT) \
                 FROM pragma_table_xinfo(?1, ?2) ORDER BY cid",
                at(),
            )
            .await?;
        // Hidden 1 is a virtual table's own column; 2 and 3 are generated.
        let raw: Vec<_> = raw.iter().filter(|r| text(&r[5]) != "1").collect();
        if raw.is_empty() {
            return Ok(TableInfo::default());
        }
        let mut pk: Vec<(i64, String)> = raw
            .iter()
            .filter_map(|r| int(&r[4]).filter(|n| *n > 0).map(|n| (n, text(&r[0]))))
            .collect();
        pk.sort();
        let mut primary_key: Vec<String> = pk.into_iter().map(|(_, n)| n).collect();
        // `INTEGER PRIMARY KEY` is an alias of the rowid: NULL picks the next number.
        let rowid_alias = has_rowid
            && primary_key.len() == 1
            && raw.iter().any(|r| {
                text(&r[0]) == primary_key[0] && text(&r[1]).eq_ignore_ascii_case("integer")
            });
        let columns: Vec<Column> = raw
            .iter()
            .map(|r| {
                let name = text(&r[0]);
                let declared = text(&r[1]).to_lowercase();
                let is_pk = primary_key.contains(&name);
                let extra = if matches!(text(&r[5]).as_str(), "2" | "3") {
                    "generated"
                } else if rowid_alias && is_pk {
                    "auto_increment (rowid alias)"
                } else {
                    ""
                };
                Column {
                    data_type: if declared.is_empty() {
                        "any".into()
                    } else {
                        declared
                    },
                    nullable: text(&r[2]) != "1" && !is_pk,
                    default: r[3].clone(),
                    extra: extra.into(),
                    name,
                    ..Column::default()
                }
            })
            .collect();

        let mut indexes: Vec<Index> = Vec::new();
        let listed = self
            .rows(
                "SELECT CAST(l.name AS TEXT), CAST(l.\"unique\" AS TEXT), CAST(l.origin AS TEXT), \
                   (SELECT CAST(s.sql AS TEXT) FROM sqlite_schema s WHERE s.type = 'index' AND s.name = l.name) \
                 FROM pragma_index_list(?1, ?2) l ORDER BY l.origin <> 'pk', l.seq",
                at(),
            )
            .await?;
        for r in &listed {
            let name = text(&r[0]);
            let parts = self
                .rows(
                    "SELECT CAST(name AS TEXT) FROM pragma_index_info(?1, ?2) ORDER BY seqno",
                    vec![Some(name.clone()), Some(schema.to_string())],
                )
                .await?;
            let unique = text(&r[1]) == "1";
            let shown: Vec<String> = parts
                .iter()
                .map(|p| p[0].clone().unwrap_or_else(|| "(expression)".into()))
                .collect();
            indexes.push(Index {
                primary: text(&r[2]) == "pk",
                definition: r[3].clone().unwrap_or_else(|| {
                    format!(
                        "{}({})",
                        if unique { "UNIQUE " } else { "" },
                        shown.join(", ")
                    )
                }),
                columns: parts.iter().filter_map(|p| p[0].clone()).collect(),
                unique,
                name,
            });
        }
        // A rowid alias has no index of its own.
        if !primary_key.is_empty() && !indexes.iter().any(|i| i.primary) {
            indexes.insert(
                0,
                Index {
                    name: "rowid".into(),
                    definition: format!(
                        "PRIMARY KEY({}), the rowid itself",
                        primary_key.join(", ")
                    ),
                    columns: primary_key.clone(),
                    unique: true,
                    primary: true,
                },
            );
        }

        let rows = self
            .rows(
                "SELECT CAST(id AS TEXT), CAST(\"table\" AS TEXT), CAST(\"from\" AS TEXT), \
                   CAST(\"to\" AS TEXT) FROM pragma_foreign_key_list(?1, ?2) ORDER BY id, seq",
                at(),
            )
            .await?;
        let mut foreign_keys = Vec::new();
        for (_, parts) in groups(rows) {
            let ref_table = text(&parts[0][1]);
            let mut ref_columns: Vec<String> = parts.iter().filter_map(|r| r[3].clone()).collect();
            if ref_columns.len() != parts.len() {
                // `REFERENCES parent` with no column list means parent's primary key.
                let pk = self
                    .rows(
                        "SELECT CAST(name AS TEXT) FROM pragma_table_info(?1, ?2) \
                         WHERE pk > 0 ORDER BY pk",
                        vec![Some(ref_table.clone()), Some(schema.to_string())],
                    )
                    .await?;
                ref_columns = first_col(pk);
            }
            let columns: Vec<String> = parts.iter().map(|r| text(&r[2])).collect();
            foreign_keys.push(ForeignKey {
                // SQLite foreign keys have no names.
                name: format!("{} -> {ref_table}", columns.join(", ")),
                columns,
                ref_schema: schema.to_string(),
                ref_table,
                ref_columns,
            });
        }

        let mut rowid_key = None;
        if primary_key.is_empty() && has_rowid {
            // The rowid has three names; use one that no column hides.
            if let Some(alias) = ["rowid", "_rowid_", "oid"]
                .into_iter()
                .find(|a| !columns.iter().any(|c| c.name.eq_ignore_ascii_case(a)))
            {
                rowid_key = Some(alias.to_string());
                primary_key = vec![alias.to_string()];
            }
        }
        Ok(TableInfo {
            columns,
            primary_key,
            indexes,
            foreign_keys,
            rowid_key,
        })
    }

    /// Prove that each row of `set` is one row of one table, or say why not.
    ///
    /// Two independent checks must agree: the SQL text is a plain SELECT from
    /// a single table, and the server reports that the key columns come
    /// straight from that table. Nothing is inferred from column names.
    pub async fn map_result(&self, sql: &str, set: &ResultSet) -> Result<Mapped, String> {
        let e = self.engine();
        let written = parse::single_table_select(sql, e)?;
        let mut sources = set.sources.iter().flatten();
        let Some(first) = sources.next() else {
            return Err("no column comes straight from a table".into());
        };
        if !sources.all(|s| s.same_table(first)) {
            return Err("its columns come from more than one table".into());
        }
        let found = match first {
            Source::Pg { table, .. } => {
                self.rows(
                    "SELECT n.nspname::text, c.relname::text FROM pg_class c \
                     JOIN pg_namespace n ON n.oid = c.relnamespace \
                     WHERE c.oid = CAST($1 AS oid) AND c.relkind IN ('r', 'p')",
                    vec![Some(table.to_string())],
                )
                .await?
            }
            Source::My { table, .. } => {
                self.rows(
                    "SELECT CAST(TABLE_SCHEMA AS CHAR), CAST(TABLE_NAME AS CHAR) \
                     FROM information_schema.TABLES \
                     WHERE CONCAT(TABLE_SCHEMA, '.', TABLE_NAME) = ? AND TABLE_TYPE = 'BASE TABLE'",
                    vec![Some(table.clone())],
                )
                .await?
            }
            Source::Lite { table, .. } => {
                self.rows(
                    "SELECT 'main', CAST(name AS TEXT) FROM sqlite_schema \
                     WHERE type = 'table' AND name = ?",
                    vec![Some(table.clone())],
                )
                .await?
            }
        };
        let [row] = &found[..] else {
            return Err("it does not read from an ordinary table".into());
        };
        let (schema, table) = (text(&row[0]), text(&row[1]));
        let same_name = match e {
            Engine::Postgres => table == written,
            Engine::Mysql | Engine::Sqlite => table.eq_ignore_ascii_case(&written),
        };
        if !same_name {
            return Err("it reads the table through a view".into());
        }
        let info = self.table_info(&schema, &table).await?;
        if let Some(reason) = info.no_row_key() {
            return Err(reason.into());
        }
        let source_columns: Vec<Option<String>> = set
            .sources
            .iter()
            .map(|s| {
                let s = s.as_ref()?;
                info.columns
                    .iter()
                    .find(|c| match s {
                        Source::Pg { column, .. } => c.attnum == *column,
                        Source::My { column, .. } | Source::Lite { column, .. } => {
                            c.name.eq_ignore_ascii_case(column)
                        }
                    })
                    .map(|c| c.name.clone())
                    .or_else(|| match (s, &info.rowid_key) {
                        // The hidden rowid is not among the columns.
                        (Source::Lite { column, .. }, Some(k))
                            if ["rowid", "_rowid_", "oid"]
                                .iter()
                                .any(|a| column.eq_ignore_ascii_case(a)) =>
                        {
                            Some(k.clone())
                        }
                        _ => None,
                    })
            })
            .collect();
        let mut key_positions = Vec::new();
        for k in &info.primary_key {
            let at: Vec<usize> = (0..source_columns.len())
                .filter(|&i| source_columns[i].as_ref() == Some(k))
                .collect();
            match at[..] {
                [i] => key_positions.push(i),
                [] => return Err(format!("the result does not include the key column {k}")),
                _ => return Err(format!("the key column {k} appears more than once")),
            }
        }
        Ok(Mapped {
            schema,
            table,
            info,
            key_positions,
            source_columns,
        })
    }

    /// Routines, events, sequences and types of a schema.
    pub async fn objects(&self, schema: &str) -> Result<Vec<ObjectGroup>, String> {
        let e = self.engine();
        let s = vec![Some(schema.to_string())];
        let q = |name: &str| qualified(e, schema, name);
        match e {
            Engine::Postgres => {
                let routines = self
                    .rows(
                        "SELECT p.proname::text || '(' || pg_get_function_identity_arguments(p.oid) || ')', \
                           CASE p.prokind WHEN 'p' THEN 'procedure' WHEN 'a' THEN 'aggregate' \
                             WHEN 'w' THEN 'window' ELSE 'function' END, p.oid::text \
                         FROM pg_proc p JOIN pg_namespace n ON n.oid = p.pronamespace \
                         WHERE n.nspname = $1 AND NOT EXISTS (SELECT 1 FROM pg_depend d \
                           WHERE d.classid = 'pg_proc'::regclass AND d.objid = p.oid AND d.deptype = 'e') \
                         ORDER BY 1",
                        s.clone(),
                    )
                    .await?;
                let sequences = self
                    .rows(
                        "SELECT c.relname::text FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
                         WHERE n.nspname = $1 AND c.relkind = 'S' ORDER BY 1",
                        s.clone(),
                    )
                    .await?;
                let types = self
                    .rows(
                        "SELECT t.typname::text, CASE t.typtype WHEN 'e' THEN 'enum' WHEN 'd' THEN 'domain' \
                           WHEN 'r' THEN 'range' ELSE 'composite' END, t.oid::text \
                         FROM pg_type t JOIN pg_namespace n ON n.oid = t.typnamespace \
                         LEFT JOIN pg_class c ON c.oid = t.typrelid \
                         WHERE n.nspname = $1 AND t.typtype IN ('e','d','r','c') \
                           AND (t.typrelid = 0 OR c.relkind = 'c') AND NOT EXISTS (SELECT 1 FROM pg_depend d \
                           WHERE d.classid = 'pg_type'::regclass AND d.objid = t.oid AND d.deptype = 'e') \
                         ORDER BY 1",
                        s,
                    )
                    .await?;
                Ok(vec![
                    ObjectGroup {
                        title: "Routines",
                        items: routines
                            .iter()
                            .map(|r| {
                                let oid = text(&r[2]);
                                Object {
                                    name: text(&r[0]),
                                    detail: text(&r[1]),
                                    sql: if r[1].as_deref() == Some("aggregate") {
                                        format!("SELECT * FROM pg_aggregate WHERE aggfnoid = {oid}")
                                    } else {
                                        format!("SELECT pg_get_functiondef({oid})")
                                    },
                                }
                            })
                            .collect(),
                        templates: vec![
                            (
                                "Create function",
                                format!(
                                    "CREATE FUNCTION {}(a integer, b integer) RETURNS integer\nLANGUAGE sql\nAS $$\n  SELECT a + b\n$$",
                                    q("new_function")
                                ),
                            ),
                            (
                                "Create procedure",
                                format!(
                                    "CREATE PROCEDURE {}()\nLANGUAGE plpgsql\nAS $$\nBEGIN\n  -- statements\nEND\n$$",
                                    q("new_procedure")
                                ),
                            ),
                        ],
                    },
                    ObjectGroup {
                        title: "Sequences",
                        items: first_col(sequences)
                            .into_iter()
                            .map(|name| Object {
                                sql: format!("SELECT * FROM {}", q(&name)),
                                detail: String::new(),
                                name,
                            })
                            .collect(),
                        templates: vec![(
                            "Create sequence",
                            format!("CREATE SEQUENCE {} START 1", q("new_sequence")),
                        )],
                    },
                    ObjectGroup {
                        title: "Types",
                        items: types
                            .iter()
                            .map(|r| {
                                let oid = text(&r[2]);
                                Object {
                                    name: text(&r[0]),
                                    detail: text(&r[1]),
                                    sql: if r[1].as_deref() == Some("enum") {
                                        format!("SELECT enumlabel FROM pg_enum WHERE enumtypid = {oid} ORDER BY enumsortorder")
                                    } else {
                                        format!("SELECT * FROM pg_type WHERE oid = {oid}")
                                    },
                                }
                            })
                            .collect(),
                        templates: vec![(
                            "Create enum type",
                            format!("CREATE TYPE {} AS ENUM ('one', 'two')", q("new_type")),
                        )],
                    },
                ])
            }
            Engine::Sqlite => {
                let triggers = self
                    .rows(
                        "SELECT CAST(name AS TEXT), CAST(tbl_name AS TEXT) FROM sqlite_schema \
                         WHERE type = 'trigger' ORDER BY name",
                        vec![],
                    )
                    .await?;
                Ok(vec![ObjectGroup {
                    title: "Triggers",
                    items: triggers
                        .iter()
                        .map(|r| Object {
                            name: text(&r[0]),
                            detail: format!("on {}", text(&r[1])),
                            sql: format!(
                                "SELECT sql FROM sqlite_schema WHERE type = 'trigger' AND name = {}",
                                quote_literal(e, &text(&r[0]))
                            ),
                        })
                        .collect(),
                    templates: vec![(
                        "Create trigger",
                        format!(
                            "CREATE TRIGGER {}\nAFTER INSERT ON {}\nBEGIN\n  SELECT 1;\nEND",
                            q("new_trigger"),
                            quote_ident(e, "table_name")
                        ),
                    )],
                }])
            }
            Engine::Mysql => {
                let show = |r: &Vec<Cell>, kind: String| Object {
                    name: text(&r[0]),
                    detail: kind.to_lowercase(),
                    sql: format!("SHOW CREATE {kind} {}", q(&text(&r[0]))),
                };
                let routines = self
                    .rows(
                        "SELECT CAST(ROUTINE_NAME AS CHAR), CAST(ROUTINE_TYPE AS CHAR) \
                         FROM information_schema.ROUTINES WHERE ROUTINE_SCHEMA = ? ORDER BY ROUTINE_NAME",
                        s.clone(),
                    )
                    .await?;
                let events = self
                    .rows(
                        "SELECT CAST(EVENT_NAME AS CHAR) FROM information_schema.EVENTS \
                         WHERE EVENT_SCHEMA = ? ORDER BY EVENT_NAME",
                        s,
                    )
                    .await?;
                Ok(vec![
                    ObjectGroup {
                        title: "Routines",
                        items: routines.iter().map(|r| show(r, text(&r[1]))).collect(),
                        templates: vec![
                            (
                                "Create function",
                                format!(
                                    "CREATE FUNCTION {}(a INT, b INT) RETURNS INT\nDETERMINISTIC\nRETURN a + b",
                                    q("new_function")
                                ),
                            ),
                            (
                                "Create procedure",
                                format!(
                                    "CREATE PROCEDURE {}()\nBEGIN\n  SELECT 1;\nEND",
                                    q("new_procedure")
                                ),
                            ),
                        ],
                    },
                    ObjectGroup {
                        title: "Events",
                        items: events.iter().map(|r| show(r, "EVENT".into())).collect(),
                        templates: vec![(
                            "Create event",
                            format!(
                                "CREATE EVENT {}\nON SCHEDULE EVERY 1 DAY\nDO\n  SELECT 1",
                                q("new_event")
                            ),
                        )],
                    },
                ])
            }
        }
    }
}

/// SQL templates for new tables and views.
pub fn create_templates(e: Engine, schema: &str) -> [(&'static str, String); 2] {
    let text = if e == Engine::Sqlite {
        "text"
    } else {
        "varchar(255)"
    };
    let id = match e {
        Engine::Postgres => "id bigint GENERATED BY DEFAULT AS IDENTITY PRIMARY KEY",
        Engine::Mysql => "id BIGINT UNSIGNED AUTO_INCREMENT PRIMARY KEY",
        Engine::Sqlite => "id INTEGER PRIMARY KEY AUTOINCREMENT",
    };
    [
        (
            "Create table",
            format!(
                "CREATE TABLE {} (\n  {id},\n  name {text} NOT NULL\n)",
                qualified(e, schema, "new_table")
            ),
        ),
        (
            "Create view",
            format!(
                "CREATE VIEW {} AS\nSELECT {} AS {}",
                qualified(e, schema, "new_view"),
                quote_literal(e, "hello"),
                quote_ident(e, "greeting")
            ),
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(name: &str, kind: &str) -> (String, String) {
        (name.into(), kind.into())
    }

    #[test]
    fn builds_table_actions() {
        let two = [t("a", "table"), t("v", "view"), t("b", "table")];
        assert_eq!(
            table_action_sql(Engine::Postgres, "drop", "s", &two).unwrap(),
            [r#"DROP VIEW "s"."v""#, r#"DROP TABLE "s"."a", "s"."b""#]
        );
        assert!(table_action_sql(Engine::Postgres, "truncate", "s", &two).is_err());
        let two = [t("a", "table"), t("b", "table")];
        assert_eq!(
            table_action_sql(Engine::Postgres, "truncate", "s", &two).unwrap(),
            [r#"TRUNCATE "s"."a", "s"."b""#]
        );
        assert_eq!(
            table_action_sql(Engine::Mysql, "truncate", "s", &two).unwrap(),
            ["TRUNCATE TABLE `s`.`a`", "TRUNCATE TABLE `s`.`b`"]
        );
        assert_eq!(
            table_action_sql(Engine::Mysql, "optimize", "s", &two).unwrap(),
            ["OPTIMIZE TABLE `s`.`a`, `s`.`b`"]
        );
        assert!(table_action_sql(Engine::Postgres, "optimize", "s", &two).is_err());
        assert!(table_action_sql(Engine::Postgres, "drop; --", "s", &two).is_err());
        assert!(table_action_sql(Engine::Mysql, "drop", "s", &[]).is_err());
    }

    #[test]
    fn builds_sqlite_table_actions() {
        let e = Engine::Sqlite;
        let two = [t("a", "table"), t("v", "view"), t("b", "table")];
        // One table per statement, views first, all in one transaction.
        assert_eq!(
            table_action_sql(e, "drop", "main", &two).unwrap(),
            [
                "BEGIN",
                r#"DROP VIEW "main"."v""#,
                r#"DROP TABLE "main"."a""#,
                r#"DROP TABLE "main"."b""#,
                "COMMIT"
            ]
        );
        let tables = [t("a", "table"), t("we\"ird", "table")];
        assert_eq!(
            table_action_sql(e, "truncate", "main", &tables).unwrap(),
            [
                "BEGIN",
                r#"DELETE FROM "main"."a""#,
                r#"DELETE FROM "main"."we""ird""#,
                "COMMIT"
            ]
        );
        assert_eq!(
            table_action_sql(e, "analyze", "main", &tables[..1]).unwrap(),
            ["BEGIN", r#"ANALYZE "main"."a""#, "COMMIT"]
        );
        assert!(table_action_sql(e, "truncate", "main", &two).is_err());
        assert!(table_action_sql(e, "vacuum", "main", &tables).is_err());
        assert!(table_action_sql(e, "drop", "main", &[]).is_err());
    }

    #[test]
    fn knows_binary_columns() {
        let col = |t: &str| Column {
            data_type: t.into(),
            ..Column::default()
        };
        assert!(
            col("BLOB").is_binary() && col("blob").is_binary() && col("varbinary(16)").is_binary()
        );
        assert!(!col("text").is_binary() && !col("any").is_binary());
    }
}
