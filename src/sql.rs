//! Pure SQL text builders. Values always go in as bind parameters; only
//! identifiers (quoted here) and catalog type names are written into the text.

use crate::config::Engine;

/// Quote an identifier for the engine. Embedded quote characters are doubled.
pub fn quote_ident(engine: Engine, ident: &str) -> String {
    match engine {
        Engine::Postgres => format!("\"{}\"", ident.replace('"', "\"\"")),
        Engine::Mysql => format!("`{}`", ident.replace('`', "``")),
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

/// Expression that turns any column value into text.
pub fn as_text(engine: Engine, expr: &str) -> String {
    match engine {
        Engine::Postgres => format!("CAST({expr} AS text)"),
        Engine::Mysql => format!("CAST({expr} AS CHAR)"),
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

/// A column that takes part in a write: its name and, for PostgreSQL, the
/// type the text parameter is cast to (from `format_type`, so catalog-sourced).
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
            Engine::Mysql => "?".to_string(),
        }
    }

    /// A plain text placeholder.
    fn text(&mut self) -> String {
        self.value("")
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Filter {
    /// Match the text against one column.
    Column(String),
    /// Match the text against any column.
    Any,
}

/// Parts of a row-grid query.
pub struct Select<'a> {
    pub engine: Engine,
    pub schema: &'a str,
    pub table: &'a str,
    pub columns: &'a [String],
    pub filter: Option<Filter>,
    pub sort: Option<(&'a str, bool)>,
    pub limit: Option<u64>,
    pub offset: u64,
}

/// WHERE clause for a filter, and how many times the filter value must be bound.
fn where_filter(
    engine: Engine,
    columns: &[String],
    filter: &Option<Filter>,
    p: &mut Params,
) -> (String, usize) {
    let like = match engine {
        Engine::Postgres => "ILIKE",
        Engine::Mysql => "LIKE",
    };
    let targets: Vec<&String> = match filter {
        None => return (String::new(), 0),
        Some(Filter::Column(c)) => vec![c],
        Some(Filter::Any) => columns.iter().collect(),
    };
    if targets.is_empty() {
        return (String::new(), 0);
    }
    // PostgreSQL can reuse $1; MySQL needs one bound value per `?`.
    let (parts, binds): (Vec<String>, usize) = match engine {
        Engine::Postgres => {
            let ph = p.text();
            (
                targets
                    .iter()
                    .map(|c| format!("{} {like} {ph}", as_text(engine, &quote_ident(engine, c))))
                    .collect(),
                1,
            )
        }
        Engine::Mysql => (
            targets
                .iter()
                .map(|c| {
                    format!(
                        "{} {like} {}",
                        as_text(engine, &quote_ident(engine, c)),
                        p.text()
                    )
                })
                .collect(),
            targets.len(),
        ),
    };
    (format!(" WHERE ({})", parts.join(" OR ")), binds)
}

/// `SELECT` of all columns as text. Returns the SQL and how many times the
/// filter value must be bound.
pub fn select(s: &Select) -> (String, usize) {
    let e = s.engine;
    let cols: Vec<String> = s
        .columns
        .iter()
        .map(|c| {
            let q = quote_ident(e, c);
            format!("{} AS {}", as_text(e, &q), q)
        })
        .collect();
    let mut p = Params::new(e);
    let (filter, binds) = where_filter(e, s.columns, &s.filter, &mut p);
    let mut sql = format!(
        "SELECT {} FROM {}{}",
        if cols.is_empty() {
            "*".to_string()
        } else {
            cols.join(", ")
        },
        qualified(e, s.schema, s.table),
        filter
    );
    if let Some((col, desc)) = s.sort {
        // Qualify the column: a bare name would sort by the text alias.
        sql.push_str(&format!(
            " ORDER BY {}.{} {}",
            qualified(e, s.schema, s.table),
            quote_ident(e, col),
            if desc { "DESC" } else { "ASC" }
        ));
    }
    if let Some(limit) = s.limit {
        sql.push_str(&format!(" LIMIT {limit} OFFSET {}", s.offset));
    }
    (sql, binds)
}

/// `SELECT COUNT(*)` with the same filter as [`select`].
pub fn count(
    engine: Engine,
    schema: &str,
    table: &str,
    columns: &[String],
    filter: &Option<Filter>,
) -> (String, usize) {
    let mut p = Params::new(engine);
    let (w, binds) = where_filter(engine, columns, filter, &mut p);
    (
        format!(
            "SELECT {} FROM {}{}",
            as_text(engine, "COUNT(*)"),
            qualified(engine, schema, table),
            w
        ),
        binds,
    )
}

fn pk_where(engine: Engine, pk: &[TypedCol], p: &mut Params) -> String {
    pk.iter()
        .map(|c| format!("{} = {}", quote_ident(engine, &c.name), p.value(&c.cast)))
        .collect::<Vec<_>>()
        .join(" AND ")
}

/// One row by primary key, all columns as text. Binds: the pk values.
pub fn select_one(
    engine: Engine,
    schema: &str,
    table: &str,
    columns: &[String],
    pk: &[TypedCol],
) -> String {
    let cols: Vec<String> = columns
        .iter()
        .map(|c| {
            let q = quote_ident(engine, c);
            format!("{} AS {}", as_text(engine, &q), q)
        })
        .collect();
    let mut p = Params::new(engine);
    format!(
        "SELECT {} FROM {} WHERE {}",
        cols.join(", "),
        qualified(engine, schema, table),
        pk_where(engine, pk, &mut p)
    )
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

/// Binds: the pk values.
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
    use Engine::{Mysql, Postgres};

    fn tc(name: &str, cast: &str) -> TypedCol {
        TypedCol {
            name: name.into(),
            cast: cast.into(),
        }
    }

    #[test]
    fn quotes_identifiers() {
        assert_eq!(quote_ident(Postgres, "users"), "\"users\"");
        assert_eq!(quote_ident(Postgres, "we\"ird"), "\"we\"\"ird\"");
        assert_eq!(quote_ident(Mysql, "users"), "`users`");
        assert_eq!(quote_ident(Mysql, "we`ird"), "`we``ird`");
        // other engine's quote char passes through untouched
        assert_eq!(quote_ident(Mysql, "a\"b"), "`a\"b`");
        assert_eq!(quote_ident(Postgres, "a`b"), "\"a`b\"");
        assert_eq!(qualified(Postgres, "public", "t"), "\"public\".\"t\"");
    }

    #[test]
    fn injection_attempt_stays_inside_quotes() {
        let evil = "x\"; DROP TABLE users; --";
        let q = quote_ident(Postgres, evil);
        assert_eq!(q, "\"x\"\"; DROP TABLE users; --\"");
        let evil = "x`; DROP TABLE users; --";
        assert_eq!(quote_ident(Mysql, evil), "`x``; DROP TABLE users; --`");
    }

    #[test]
    fn escapes_like() {
        assert_eq!(escape_like("50%_a\\b"), "50\\%\\_a\\\\b");
    }

    #[test]
    fn builds_select_postgres() {
        let cols = vec!["id".to_string(), "name".to_string()];
        let (sql, binds) = select(&Select {
            engine: Postgres,
            schema: "public",
            table: "t",
            columns: &cols,
            filter: Some(Filter::Any),
            sort: Some(("name", true)),
            limit: Some(50),
            offset: 100,
        });
        assert_eq!(
            sql,
            "SELECT CAST(\"id\" AS text) AS \"id\", CAST(\"name\" AS text) AS \"name\" \
             FROM \"public\".\"t\" WHERE (CAST(\"id\" AS text) ILIKE $1 OR CAST(\"name\" AS text) ILIKE $1) \
             ORDER BY \"public\".\"t\".\"name\" DESC LIMIT 50 OFFSET 100"
        );
        assert_eq!(binds, 1);
    }

    #[test]
    fn builds_select_mysql() {
        let cols = vec!["id".to_string(), "name".to_string()];
        let (sql, binds) = select(&Select {
            engine: Mysql,
            schema: "app",
            table: "t",
            columns: &cols,
            filter: Some(Filter::Any),
            sort: None,
            limit: Some(10),
            offset: 0,
        });
        assert_eq!(
            sql,
            "SELECT CAST(`id` AS CHAR) AS `id`, CAST(`name` AS CHAR) AS `name` FROM `app`.`t` \
             WHERE (CAST(`id` AS CHAR) LIKE ? OR CAST(`name` AS CHAR) LIKE ?) LIMIT 10 OFFSET 0"
        );
        assert_eq!(binds, 2);
        let (sql, binds) = count(
            Mysql,
            "app",
            "t",
            &cols,
            &Some(Filter::Column("name".into())),
        );
        assert_eq!(
            sql,
            "SELECT CAST(COUNT(*) AS CHAR) FROM `app`.`t` WHERE (CAST(`name` AS CHAR) LIKE ?)"
        );
        assert_eq!(binds, 1);
    }

    #[test]
    fn builds_writes_postgres() {
        let pk = [tc("id", "integer")];
        assert_eq!(
            update(
                Postgres,
                "s",
                "t",
                &[tc("name", "text"), tc("at", "timestamp with time zone")],
                &pk
            ),
            "UPDATE \"s\".\"t\" SET \"name\" = CAST($1 AS text), \"at\" = CAST($2 AS timestamp with time zone) \
             WHERE \"id\" = CAST($3 AS integer)"
        );
        assert_eq!(
            insert(Postgres, "s", "t", &[tc("name", "text")]),
            "INSERT INTO \"s\".\"t\" (\"name\") VALUES (CAST($1 AS text))"
        );
        assert_eq!(
            insert(Postgres, "s", "t", &[]),
            "INSERT INTO \"s\".\"t\" DEFAULT VALUES"
        );
        assert_eq!(
            delete(Postgres, "s", "t", &[tc("a", "integer"), tc("b", "uuid")]),
            "DELETE FROM \"s\".\"t\" WHERE \"a\" = CAST($1 AS integer) AND \"b\" = CAST($2 AS uuid)"
        );
        assert_eq!(
            select_one(Postgres, "s", "t", &["id".into()], &pk),
            "SELECT CAST(\"id\" AS text) AS \"id\" FROM \"s\".\"t\" WHERE \"id\" = CAST($1 AS integer)"
        );
    }

    #[test]
    fn builds_writes_mysql() {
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
