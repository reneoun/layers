//! Pure SQL text builders.
//!
//! Writes always take their values as bind parameters. The row grid's SELECT
//! is shown to the user as SQL text, so there (and in exports, which are
//! read-only) values are written as quoted literals.

use crate::config::Engine;

/// Quote an identifier for the engine. Embedded quote characters are doubled.
pub fn quote_ident(engine: Engine, ident: &str) -> String {
    match engine {
        Engine::Postgres => format!("\"{}\"", ident.replace('"', "\"\"")),
        Engine::Mysql => format!("`{}`", ident.replace('`', "``")),
        Engine::Sqlite => format!("\"{}\"", ident.replace('"', "\"\"")),
    }
}

/// `schema.table`, both parts quoted.
pub fn qualified(engine: Engine, schema: &str, table: &str) -> String {
    format!(
        "{}.{}",
        quote_ident(engine, schema),
        quote_ident(engine, table)
    )
}

/// Quote a string literal. Backslashes are safe whatever the server's
/// `standard_conforming_strings` or `NO_BACKSLASH_ESCAPES` setting is.
pub fn quote_literal(engine: Engine, value: &str) -> String {
    let quoted = value.replace('\'', "''");
    // SQLite has no backslash escapes at all.
    if !value.contains('\\') || engine == Engine::Sqlite {
        return format!("'{quoted}'");
    }
    let escaped = quoted.replace('\\', "\\\\");
    match engine {
        Engine::Postgres => format!("E'{escaped}'"),
        Engine::Mysql | Engine::Sqlite => format!("'{escaped}'"),
    }
}

/// Expression that turns any column value into text.
pub fn as_text(engine: Engine, expr: &str) -> String {
    match engine {
        Engine::Postgres => format!("CAST({expr} AS text)"),
        Engine::Mysql => format!("CAST({expr} AS CHAR)"),
        Engine::Sqlite => format!("CAST({expr} AS TEXT)"),
    }
}

/// What to put before a statement to get its query plan.
pub fn explain_prefix(engine: Engine) -> &'static str {
    match engine {
        Engine::Sqlite => "EXPLAIN QUERY PLAN ",
        _ => "EXPLAIN ",
    }
}

/// Escape `%`, `_` and `\` so a user value matches literally inside LIKE.
pub fn escape_like(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for ch in value.chars() {
        if matches!(ch, '%' | '_' | '\\') {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

/// A column name and, for PostgreSQL, the type its text parameter is cast to
/// (from `format_type`, so catalog-sourced).
#[derive(Clone, Debug)]
pub struct TypedCol {
    pub name: String,
    pub cast: String,
}

/// Numbers parameters in order: `$1, $2, ...` for PostgreSQL, `?` for MySQL.
struct Params {
    engine: Engine,
    next: usize,
}

impl Params {
    fn new(engine: Engine) -> Self {
        Params { engine, next: 0 }
    }

    /// A placeholder for a text parameter, cast to the column type on PostgreSQL.
    fn value(&mut self, cast: &str) -> String {
        self.next += 1;
        match self.engine {
            Engine::Postgres if cast.is_empty() => format!("${}", self.next),
            Engine::Postgres => format!("CAST(${} AS {})", self.next, cast),
            Engine::Mysql | Engine::Sqlite => "?".to_string(),
        }
    }
}

/// How a filter compares a column with its value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Op {
    Contains,
    Eq,
    Ne,
    Lt,
    Gt,
    Null,
    NotNull,
}

impl Op {
    /// Operator, its URL key and its label.
    pub const ALL: [(Op, &'static str, &'static str); 7] = [
        (Op::Contains, "contains", "contains"),
        (Op::Eq, "eq", "="),
        (Op::Ne, "ne", "≠"),
        (Op::Lt, "lt", "<"),
        (Op::Gt, "gt", ">"),
        (Op::Null, "null", "is NULL"),
        (Op::NotNull, "notnull", "is not NULL"),
    ];

    pub fn parse(s: &str) -> Op {
        Op::ALL
            .iter()
            .find(|(_, key, _)| *key == s)
            .map_or(Op::Contains, |(op, _, _)| *op)
    }

    pub fn key(self) -> &'static str {
        Op::ALL
            .iter()
            .find(|(op, _, _)| *op == self)
            .map_or("contains", |(_, key, _)| key)
    }

    pub fn needs_value(self) -> bool {
        !matches!(self, Op::Null | Op::NotNull)
    }
}

/// One filter condition. An empty column means "any column" and always
/// compares with `contains`.
#[derive(Clone, Debug, PartialEq)]
pub struct Cond {
    pub col: String,
    pub op: Op,
    pub value: String,
}

/// What the row grid shows: filter, sort and page.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Grid {
    pub conds: Vec<Cond>,
    pub sort: Option<(String, bool)>,
    /// 1-based.
    pub page: u64,
    /// None means all rows.
    pub limit: Option<u64>,
}

/// Where filter values go: into the text, or into bind parameters.
enum Sink {
    Literal(Engine),
    Bind(Params, Vec<Option<String>>),
}

impl Sink {
    fn put(&mut self, value: String, cast: &str) -> String {
        match self {
            Sink::Literal(e) => quote_literal(*e, &value),
            Sink::Bind(p, values) => {
                values.push(Some(value));
                p.value(cast)
            }
        }
    }
}

/// One generator for both the visible query and the writes, so "delete all
/// matching rows" uses the same conditions as the grid the user sees.
fn where_clause(engine: Engine, columns: &[TypedCol], conds: &[Cond], sink: &mut Sink) -> String {
    let contains = |col: &str, value: &str, sink: &mut Sink| {
        format!(
            "{} {} {}{}",
            as_text(engine, &quote_ident(engine, col)),
            match engine {
                Engine::Postgres => "ILIKE",
                Engine::Mysql | Engine::Sqlite => "LIKE",
            },
            sink.put(format!("%{}%", escape_like(value)), ""),
            // SQLite's LIKE has no escape character unless it is named.
            if engine == Engine::Sqlite {
                " ESCAPE '\\'"
            } else {
                ""
            }
        )
    };
    let parts: Vec<String> = conds
        .iter()
        .map(|c| {
            if c.col.is_empty() {
                let any: Vec<String> = columns
                    .iter()
                    .map(|k| contains(&k.name, &c.value, sink))
                    .collect();
                return format!("({})", any.join(" OR "));
            }
            let col = quote_ident(engine, &c.col);
            let sign = match c.op {
                Op::Contains => return contains(&c.col, &c.value, sink),
                Op::Null => return format!("{col} IS NULL"),
                Op::NotNull => return format!("{col} IS NOT NULL"),
                Op::Eq => "=",
                Op::Ne => "<>",
                Op::Lt => "<",
                Op::Gt => ">",
            };
            let cast = columns
                .iter()
                .find(|k| k.name == c.col)
                .map_or("", |k| k.cast.as_str());
            format!("{col} {sign} {}", sink.put(c.value.clone(), cast))
        })
        .collect();
    if parts.is_empty() {
        String::new()
    } else {
        format!("WHERE {}", parts.join(" AND "))
    }
}

/// The query behind the row grid, as readable SQL for the editor.
pub fn grid_select(
    engine: Engine,
    schema: &str,
    table: &str,
    columns: &[TypedCol],
    pk: &[String],
    g: &Grid,
    show_hidden_key: bool,
) -> String {
    // A key that is not a column (SQLite's rowid) has to be selected by name.
    let hidden: Vec<String> = pk
        .iter()
        .filter(|_| show_hidden_key)
        .filter(|k| !columns.iter().any(|c| &c.name == *k))
        .map(|k| quote_ident(engine, k))
        .collect();
    let list = if hidden.is_empty() {
        "*".to_string()
    } else {
        format!("{}, *", hidden.join(", "))
    };
    let mut lines = vec![format!(
        "SELECT {list} FROM {}",
        qualified(engine, schema, table)
    )];
    let filter = where_clause(engine, columns, &g.conds, &mut Sink::Literal(engine));
    if !filter.is_empty() {
        lines.push(filter);
    }
    // The primary key comes last as a tie-breaker, so pages never overlap.
    let mut order = Vec::new();
    if let Some((col, desc)) = &g.sort {
        order.push(format!(
            "{}{}",
            quote_ident(engine, col),
            if *desc { " DESC" } else { "" }
        ));
    }
    for k in pk {
        if g.sort.as_ref().is_none_or(|(c, _)| c != k) {
            order.push(quote_ident(engine, k));
        }
    }
    if !order.is_empty() {
        lines.push(format!("ORDER BY {}", order.join(", ")));
    }
    if let Some(limit) = g.limit {
        let offset = g.page.saturating_sub(1).saturating_mul(limit);
        lines.push(if offset > 0 {
            format!("LIMIT {limit} OFFSET {offset}")
        } else {
            format!("LIMIT {limit}")
        });
    }
    lines.join("\n")
}

/// A statement with the grid's filter and its bind values.
fn filtered(
    engine: Engine,
    head: String,
    columns: &[TypedCol],
    conds: &[Cond],
) -> (String, Vec<Option<String>>) {
    let mut sink = Sink::Bind(Params::new(engine), Vec::new());
    let filter = where_clause(engine, columns, conds, &mut sink);
    let values = match sink {
        Sink::Bind(_, v) => v,
        Sink::Literal(_) => vec![],
    };
    (format!("{head} {filter}").trim_end().to_string(), values)
}

/// `SELECT COUNT(*)` with the grid's filter.
pub fn count(
    engine: Engine,
    schema: &str,
    table: &str,
    columns: &[TypedCol],
    conds: &[Cond],
) -> (String, Vec<Option<String>>) {
    let head = format!(
        "SELECT {} FROM {}",
        as_text(engine, "COUNT(*)"),
        qualified(engine, schema, table)
    );
    filtered(engine, head, columns, conds)
}

/// Delete every row the grid's filter matches.
pub fn delete_matching(
    engine: Engine,
    schema: &str,
    table: &str,
    columns: &[TypedCol],
    conds: &[Cond],
) -> (String, Vec<Option<String>>) {
    let head = format!("DELETE FROM {}", qualified(engine, schema, table));
    filtered(engine, head, columns, conds)
}

/// Rows by primary key, as SQL text (for reading and exporting).
pub fn select_rows(
    engine: Engine,
    schema: &str,
    table: &str,
    pk: &[String],
    rows: &[Vec<String>],
) -> String {
    let col = |c: &String| quote_ident(engine, c);
    let filter = if let [only] = pk {
        let list: Vec<String> = rows.iter().map(|r| quote_literal(engine, &r[0])).collect();
        format!("{} IN ({})", col(only), list.join(", "))
    } else {
        rows.iter()
            .map(|r| {
                let parts: Vec<String> = pk
                    .iter()
                    .zip(r)
                    .map(|(k, v)| format!("{} = {}", col(k), quote_literal(engine, v)))
                    .collect();
                format!("({})", parts.join(" AND "))
            })
            .collect::<Vec<_>>()
            .join(" OR ")
    };
    format!(
        "SELECT * FROM {} WHERE {filter} ORDER BY {}",
        qualified(engine, schema, table),
        pk.iter().map(col).collect::<Vec<_>>().join(", ")
    )
}

fn pk_where(engine: Engine, pk: &[TypedCol], p: &mut Params) -> String {
    pk.iter()
        .map(|c| format!("{} = {}", quote_ident(engine, &c.name), p.value(&c.cast)))
        .collect::<Vec<_>>()
        .join(" AND ")
}

/// Binds: the new values in `set` order, then the pk values.
pub fn update(
    engine: Engine,
    schema: &str,
    table: &str,
    set: &[TypedCol],
    pk: &[TypedCol],
) -> String {
    let mut p = Params::new(engine);
    let sets: Vec<String> = set
        .iter()
        .map(|c| format!("{} = {}", quote_ident(engine, &c.name), p.value(&c.cast)))
        .collect();
    format!(
        "UPDATE {} SET {} WHERE {}",
        qualified(engine, schema, table),
        sets.join(", "),
        pk_where(engine, pk, &mut p)
    )
}

/// Binds: the values in `cols` order. No columns inserts a row of defaults.
pub fn insert(engine: Engine, schema: &str, table: &str, cols: &[TypedCol]) -> String {
    let target = qualified(engine, schema, table);
    if cols.is_empty() {
        return match engine {
            Engine::Postgres => format!("INSERT INTO {target} DEFAULT VALUES"),
            Engine::Mysql => format!("INSERT INTO {target} () VALUES ()"),
            Engine::Sqlite => format!("INSERT INTO {target} DEFAULT VALUES"),
        };
    }
    let mut p = Params::new(engine);
    let names: Vec<String> = cols.iter().map(|c| quote_ident(engine, &c.name)).collect();
    let values: Vec<String> = cols.iter().map(|c| p.value(&c.cast)).collect();
    format!(
        "INSERT INTO {target} ({}) VALUES ({})",
        names.join(", "),
        values.join(", ")
    )
}

/// Delete one row. Binds: the pk values.
pub fn delete(engine: Engine, schema: &str, table: &str, pk: &[TypedCol]) -> String {
    let mut p = Params::new(engine);
    format!(
        "DELETE FROM {} WHERE {}",
        qualified(engine, schema, table),
        pk_where(engine, pk, &mut p)
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use Engine::{Mysql, Postgres, Sqlite};

    fn tc(name: &str, cast: &str) -> TypedCol {
        TypedCol {
            name: name.into(),
            cast: cast.into(),
        }
    }

    fn cond(col: &str, op: Op, value: &str) -> Cond {
        Cond {
            col: col.into(),
            op,
            value: value.into(),
        }
    }

    #[test]
    fn quotes_identifiers() {
        assert_eq!(quote_ident(Postgres, "we\"ird"), "\"we\"\"ird\"");
        assert_eq!(quote_ident(Mysql, "we`ird"), "`we``ird`");
        // the other engine's quote character passes through untouched
        assert_eq!(quote_ident(Mysql, "a\"b"), "`a\"b`");
        assert_eq!(quote_ident(Postgres, "a`b"), "\"a`b\"");
        assert_eq!(qualified(Postgres, "public", "t"), "\"public\".\"t\"");
    }

    #[test]
    fn injection_attempt_stays_inside_quotes() {
        assert_eq!(
            quote_ident(Postgres, "x\"; DROP TABLE users; --"),
            "\"x\"\"; DROP TABLE users; --\""
        );
        assert_eq!(
            quote_ident(Mysql, "x`; DROP TABLE users; --"),
            "`x``; DROP TABLE users; --`"
        );
        assert_eq!(quote_literal(Postgres, "O'Neil"), "'O''Neil'");
        assert_eq!(quote_literal(Postgres, r"a\' OR 1=1"), r"E'a\\'' OR 1=1'");
        assert_eq!(quote_literal(Mysql, r"a\' OR 1=1"), r"'a\\'' OR 1=1'");
    }

    #[test]
    fn escapes_like() {
        assert_eq!(escape_like("50%_a\\b"), "50\\%\\_a\\\\b");
    }

    #[test]
    fn builds_the_visible_grid_query() {
        let cols = [tc("id", "integer"), tc("name", "text")];
        let pk = ["id".to_string()];
        let mut g = Grid {
            page: 1,
            limit: Some(50),
            ..Grid::default()
        };
        assert_eq!(
            grid_select(Postgres, "public", "orders", &cols, &pk, &g, true),
            r#"SELECT * FROM "public"."orders"
ORDER BY "id"
LIMIT 50"#
        );
        g.page = 3;
        g.sort = Some(("name".into(), true));
        g.conds = vec![
            cond("id", Op::Gt, "5"),
            cond("", Op::Contains, "50%"),
            cond("name", Op::NotNull, ""),
        ];
        assert_eq!(
            grid_select(Postgres, "public", "orders", &cols, &pk, &g, true),
            r#"SELECT * FROM "public"."orders"
WHERE "id" > '5' AND (CAST("id" AS text) ILIKE E'%50\\%%' OR CAST("name" AS text) ILIKE E'%50\\%%') AND "name" IS NOT NULL
ORDER BY "name" DESC, "id"
LIMIT 50 OFFSET 100"#
        );
        assert_eq!(
            grid_select(Mysql, "app", "v", &cols, &[], &Grid::default(), true),
            "SELECT * FROM `app`.`v`"
        );
    }

    #[test]
    fn binds_filter_values_for_writes() {
        let cols = [tc("id", "integer"), tc("name", "text")];
        let conds = [cond("id", Op::Eq, "5"), cond("name", Op::Contains, "x")];
        assert_eq!(
            delete_matching(Postgres, "s", "t", &cols, &conds),
            (
                r#"DELETE FROM "s"."t" WHERE "id" = CAST($1 AS integer) AND CAST("name" AS text) ILIKE $2"#
                    .into(),
                vec![Some("5".into()), Some("%x%".into())]
            )
        );
        let cols = [tc("id", ""), tc("name", "")];
        assert_eq!(
            count(Mysql, "s", "t", &cols, &[cond("", Op::Contains, "x")]),
            (
                "SELECT CAST(COUNT(*) AS CHAR) FROM `s`.`t` WHERE (CAST(`id` AS CHAR) LIKE ? OR CAST(`name` AS CHAR) LIKE ?)"
                    .into(),
                vec![Some("%x%".into()), Some("%x%".into())]
            )
        );
    }

    #[test]
    fn selects_rows_by_key() {
        assert_eq!(
            select_rows(
                Mysql,
                "s",
                "t",
                &["id".into()],
                &[vec!["1".into()], vec!["2".into()]]
            ),
            "SELECT * FROM `s`.`t` WHERE `id` IN ('1', '2') ORDER BY `id`"
        );
        assert_eq!(
            select_rows(
                Postgres,
                "s",
                "t",
                &["a".into(), "b".into()],
                &[vec!["1".into(), "x'".into()]]
            ),
            r#"SELECT * FROM "s"."t" WHERE ("a" = '1' AND "b" = 'x''') ORDER BY "a", "b""#
        );
    }

    #[test]
    fn builds_sqlite_sql() {
        let cols = [tc("id", ""), tc("we\"ird", "")];
        assert_eq!(quote_ident(Sqlite, "we\"ird"), "\"we\"\"ird\"");
        assert_eq!(
            quote_literal(Sqlite, r"a\'b"),
            r"'a\''b'",
            "no backslash escapes"
        );
        assert_eq!(as_text(Sqlite, "x"), "CAST(x AS TEXT)");
        let g = Grid {
            conds: vec![cond("", Op::Contains, "5%"), cond("id", Op::Gt, "3")],
            sort: Some(("we\"ird".into(), false)),
            page: 2,
            limit: Some(10),
        };
        // A key that is not a column (rowid) is selected by name.
        assert_eq!(
            grid_select(Sqlite, "main", "t", &cols, &["rowid".into()], &g, true),
            r#"SELECT "rowid", * FROM "main"."t"
WHERE (CAST("id" AS TEXT) LIKE '%5\%%' ESCAPE '\' OR CAST("we""ird" AS TEXT) LIKE '%5\%%' ESCAPE '\') AND "id" > '3'
ORDER BY "we""ird", "rowid"
LIMIT 10 OFFSET 10"#
        );
        assert_eq!(
            grid_select(
                Sqlite,
                "main",
                "t",
                &cols,
                &["rowid".into()],
                &Grid::default(),
                false
            ),
            "SELECT * FROM \"main\".\"t\"\nORDER BY \"rowid\""
        );
        assert_eq!(
            grid_select(
                Sqlite,
                "main",
                "t",
                &cols,
                &["id".into()],
                &Grid::default(),
                true
            ),
            "SELECT * FROM \"main\".\"t\"\nORDER BY \"id\""
        );
        assert_eq!(
            delete_matching(Sqlite, "main", "t", &cols, &[cond("id", Op::Eq, "5")]),
            (
                "DELETE FROM \"main\".\"t\" WHERE \"id\" = ?".into(),
                vec![Some("5".into())]
            )
        );
        assert_eq!(
            update(Sqlite, "main", "t", &[tc("a", "")], &[tc("rowid", "")]),
            "UPDATE \"main\".\"t\" SET \"a\" = ? WHERE \"rowid\" = ?"
        );
        assert_eq!(
            insert(Sqlite, "main", "t", &[]),
            "INSERT INTO \"main\".\"t\" DEFAULT VALUES"
        );
        assert_eq!(explain_prefix(Sqlite), "EXPLAIN QUERY PLAN ");
        assert_eq!(explain_prefix(Mysql), "EXPLAIN ");
    }

    #[test]
    fn builds_writes() {
        let pk = [tc("id", "integer")];
        assert_eq!(
            update(
                Postgres,
                "s",
                "t",
                &[tc("name", "text"), tc("at", "timestamp with time zone")],
                &pk
            ),
            r#"UPDATE "s"."t" SET "name" = CAST($1 AS text), "at" = CAST($2 AS timestamp with time zone) WHERE "id" = CAST($3 AS integer)"#
        );
        assert_eq!(
            insert(Postgres, "s", "t", &[tc("name", "text")]),
            r#"INSERT INTO "s"."t" ("name") VALUES (CAST($1 AS text))"#
        );
        assert_eq!(
            insert(Postgres, "s", "t", &[]),
            r#"INSERT INTO "s"."t" DEFAULT VALUES"#
        );
        assert_eq!(
            delete(Postgres, "s", "t", &[tc("a", "integer"), tc("b", "uuid")]),
            r#"DELETE FROM "s"."t" WHERE "a" = CAST($1 AS integer) AND "b" = CAST($2 AS uuid)"#
        );
        let pk = [tc("id", "")];
        assert_eq!(
            update(Mysql, "s", "t", &[tc("name", "")], &pk),
            "UPDATE `s`.`t` SET `name` = ? WHERE `id` = ?"
        );
        assert_eq!(
            insert(Mysql, "s", "t", &[tc("a", ""), tc("b", "")]),
            "INSERT INTO `s`.`t` (`a`, `b`) VALUES (?, ?)"
        );
        assert_eq!(
            insert(Mysql, "s", "t", &[]),
            "INSERT INTO `s`.`t` () VALUES ()"
        );
        assert_eq!(
            delete(Mysql, "s", "t", &pk),
            "DELETE FROM `s`.`t` WHERE `id` = ?"
        );
    }
}
